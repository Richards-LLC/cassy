//! Resolve recognized shell filesystem effects before applying the workspace
//! policy. This is deliberately a bounded recognizer, never a shell evaluator.
use super::*;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

#[derive(Default)]
pub(super) struct ShellEffects {
    /// Effective target and, for relative redirections, its original spelling.
    pub writes: Vec<(String, Option<String>)>,
    pub directory_sinks: HashSet<String>,
    pub edits: Vec<String>,
    pub deletes: Vec<(String, bool)>,
    pub links: Vec<(ShellLink, PathBuf)>,
    read_contexts: Option<Vec<ShellReadContext>>,
    /// The read projection saw a function or coprocess body.
    deferred_bodies: bool,
    subscript_payload: bool,
}

type Directories = Vec<Option<PathBuf>>;

pub(super) fn project_generated_artifact_preview(
    script: &str,
    artifact_root: impl FnOnce() -> Option<PathBuf>,
) -> Option<String> {
    let (name, substitution) = script.trim_start_matches([' ', '\t', '\n']).split_once("=$(")?;
    if !is_shell_variable_name(name) || !name.as_bytes().first()?.is_ascii_lowercase() {
        return None;
    }
    let closing = substitution_end(substitution.as_bytes(), 0, 0)?;
    let body = factory_shell_lex(&substitution[..closing], ShellProjection::Words, 0);
    if body.unresolved_at.is_some() || !body.literals.iter().all(|literal| *literal) {
        return None;
    }
    let words = body.tokens.iter().map(|token| match token {
        ShellToken::Word(word) => Some(word.as_str()),
        _ => None,
    }).collect::<Option<Vec<_>>>()?;
    let (parent, template) = match words.as_slice() {
        ["mktemp", "-d", "-p", parent] => (Path::new(parent), "tmp.XXXXXXXXXX"),
        ["mktemp", "-d", "-p", parent, template] | ["mktemp", "-d", "-p", parent, "--", template] => {
            (Path::new(parent), *template)
        }
        ["mktemp", "-d", template] | ["mktemp", "-d", "--", template] => {
            let path = Path::new(template);
            (path.parent()?, path.file_name()?.to_str()?)
        }
        _ => return None,
    };
    if !template.ends_with("XXX") || !plain_preview_filename(template) || !parent.is_absolute()
        || parent.to_str()?.chars().any(|ch| ch.is_control() || "$`*?[]{}".contains(ch))
    {
        return None;
    }
    let mut tail = substitution[closing + 1..].trim_start_matches([' ', '\t']).strip_prefix("&&")?;
    let binding = |target: &str| {
        target == name || target.strip_prefix('{').and_then(|rest| rest.strip_suffix('}')) == Some(name)
    };
    let mut extracts = Vec::new();
    let preview = loop {
        tail = tail.trim_start_matches([' ', '\t', '\n']);
        if let Some(inner) = tail.strip_prefix('(') {
            let end = substitution_end(inner.as_bytes(), 0, 0)?;
            if !inner[end + 1..].trim_matches([' ', '\t', '\n']).is_empty() {
                return None;
            }
            let (cd, preview) = inner[..end].split_once("&&")?;
            let target = cd.trim_matches([' ', '\t', '\n']).strip_prefix("cd ")?.trim_start_matches([' ', '\t']);
            if !quoted_preview_variable(target).is_some_and(binding)
                || preview.trim_matches([' ', '\t', '\n']).is_empty()
            {
                return None;
            }
            break &inner[cd.len() + 2..=end];
        }
        let (extract, rest) = tail.split_once("&&")?;
        let lexed = factory_shell_lex(extract, ShellProjection::Words, 0);
        let [ShellToken::Word(git), ShellToken::Word(show), ShellToken::Word(spec), ShellToken::Operator('>'), ShellToken::Word(_)] = lexed.tokens.as_slice() else {
            return None;
        };
        if lexed.unresolved_at.is_some() || !lexed.literals[..3].iter().all(|literal| *literal)
            || git != "git" || show != "show" || spec.starts_with('-')
            || !spec.split_once(':').is_some_and(|(revision, path)| !revision.is_empty() && !path.is_empty())
            || !spec.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"._-@^~/:".contains(&byte))
        {
            return None;
        }
        let (variable, leaf) = quoted_preview_variable(extract[lexed.ends[3]..].trim_matches([' ', '\t']))?
            .split_once('/')?;
        if !binding(variable) || !plain_preview_filename(leaf) {
            return None;
        }
        extracts.push((spec.clone(), leaf));
        tail = rest;
    };

    let artifact_root = artifact_root()?;
    let relative = parent.strip_prefix(&artifact_root).ok()?;
    let mut components = relative.components();
    let Some(std::path::Component::Normal(task)) = components.next() else { return None; };
    if !crate::task_ownership::is_task_id(task.to_str()?)
        || !components.all(|component| matches!(component, std::path::Component::Normal(_)))
        || !std::fs::symlink_metadata(&artifact_root).ok()?.is_dir()
        || parent.canonicalize().ok()? != artifact_root.canonicalize().ok()?.join(relative)
        || !parent.is_dir()
    {
        return None;
    }
    let fresh = parent.join(UNKNOWN_DIRECTORY);
    let mut projected = format!("mkdir -- {} && ", quote(fresh.to_str()?));
    for (spec, leaf) in extracts {
        projected.push_str(&format!("git show {} > {} && ", quote(&spec), quote(fresh.join(leaf).to_str()?)));
    }
    projected.push_str(&format!("(cd {} &&{preview}", quote(fresh.to_str()?)));
    Some(projected)
}

fn plain_preview_filename(name: &str) -> bool {
    !matches!(name, "" | "." | "..")
        && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

fn quoted_preview_variable(word: &str) -> Option<&str> {
    word.strip_prefix('"')?.strip_suffix('"')?.strip_prefix('$')
}

pub(super) fn collect(command: &str, cwd: &Path) -> Result<ShellEffects, &'static str> {
    let mut effects = ShellEffects::default();
    collect_script(
        command,
        vec![Some(cwd.to_path_buf())],
        cwd,
        &HashMap::new(),
        &environment_names(),
        0,
        TRUSTED,
        &mut effects,
    )?;
    Ok(effects)
}

/// Every write the workspace guard judges in `command`, for guards that protect
/// particular files. They read the command with a looser variable model, which
/// keeps one value per name; a write admitted here must be visible to them too.
/// A command this cannot resolve is refused by the workspace guard itself.
pub(super) fn resolved_writes(command: &str, cwd: &Path) -> ShellEffects {
    collect(command, cwd).unwrap_or_default()
}

fn environment_names() -> HashSet<String> {
    ENVIRONMENT_DIRECTORIES.iter().chain(&["PWD", "OLDPWD"]).map(|name| name.to_string()).collect()
}

pub(super) const ENVIRONMENT_DIRECTORIES: [&str; 3] = ["HOME", "CDPATH", "CAS_CLONE_PATH"];

/// What a script may trust from the shells around it.
#[derive(Clone, Copy)]
struct Trust<'a> {
    /// Literal bindings: every enclosing script proved its own, and none
    /// changed this shell's environment on the way in.
    bindings: bool,
    /// Program names: every enclosing script is a plain leading run.
    programs: bool,
    /// Directory variables: no enclosing script could change a name unseen.
    directories: bool,
    /// Literal `NAME=value` words a proven parent put before this child shell.
    prefix: Option<&'a Bindings>,
}

/// Each proven name's literal value and the source offset it holds from.
type Bindings = HashMap<String, (String, usize)>;

const TRUSTED: Trust<'static> = Trust { bindings: true, programs: true, directories: true, prefix: None };

/// Opt-in read projection; `None` when the command cannot be projected.
/// Collecting workspace write effects keeps its current behavior.
pub(super) fn read_contexts(command: &str, cwd: &Path) -> Option<Vec<ShellReadContext>> {
    let mut effects = ShellEffects { read_contexts: Some(Vec::new()), ..Default::default() };
    collect_script(command, vec![Some(cwd.to_path_buf())], cwd, &HashMap::new(), &environment_names(), 0, TRUSTED, &mut effects).ok()?;
    let mut contexts = effects.read_contexts?;
    // A function body runs wherever it is later called, so every statement
    // is judged from every directory the command can reach.
    if effects.deferred_bodies {
        let mut reachable = Vec::new();
        for directory in contexts.iter().flat_map(|context| &context.directories) {
            if !reachable.contains(directory) {
                reachable.push(directory.clone());
            }
        }
        for context in &mut contexts {
            context.directories = reachable.clone();
        }
    }
    Some(contexts)
}

/// A pipe or background `&` at `at`: not `||`, `&&`, the `&` of `|&`, or
/// part of a redirection such as `>|`, `>&` or `&>`.
fn lone_operator(tokens: &[ShellToken], source: &str, ends: &[usize], at: usize) -> Option<char> {
    let ShellToken::Operator(operator @ ('|' | '&')) = tokens.get(at)? else {
        return None;
    };
    let before = at.checked_sub(1).and_then(|index| tokens.get(index));
    let joins = |token: Option<&ShellToken>| matches!(token, Some(ShellToken::Operator(other)) if other == operator);
    let redirect = matches!(before, Some(ShellToken::Operator('<' | '>')))
        || (*operator == '&'
            && (matches!(before, Some(ShellToken::Operator('|')))
                || source.get(*ends.get(at)?..).is_some_and(|rest| rest.starts_with('>'))));
    (!joins(before) && !joins(tokens.get(at + 1)) && !redirect).then_some(*operator)
}

fn quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', "'\\''"))
}

fn render(tokens: &[ShellToken]) -> String {
    let mut command = String::new();
    let mut previous_operator = false;
    for (index, token) in tokens.iter().enumerate() {
        let operator = matches!(token, ShellToken::Operator(_));
        // `<<-` is one operator, but the tokenizer leaves its dash on the delimiter
        // word. A space or a quoted dash would make the delimiter `-EOF`.
        let tab_stripping_delimiter = matches!(token, ShellToken::Word(word) if word.starts_with('-'))
            && index >= 2
            && tokens[index - 2..index] == [ShellToken::Operator('<'), ShellToken::Operator('<')];
        if !command.is_empty() && !(operator && previous_operator) && !tab_stripping_delimiter {
            command.push(' ');
        }
        match token {
            ShellToken::Word(word) if tab_stripping_delimiter => {
                command.push('-');
                command.push_str(&quote(&word[1..]));
            }
            ShellToken::Word(word) => command.push_str(&quote(word)),
            ShellToken::Operator(ch) => command.push(*ch),
        }
        previous_operator = operator;
    }
    command
}

fn rooted(raw: &str, cwd: Option<&Path>, original: &Path) -> Result<String, &'static str> {
    if raw.contains("$(") || raw.contains('`') || raw == "$" {
        return Err("an unresolved shell write target");
    }
    if Path::new(raw).is_absolute() || raw.starts_with(['~', '$']) {
        return Ok(raw.to_string());
    }
    let cwd = cwd.ok_or("a write with an unresolved effective working directory")?;
    Ok(if cwd == original {
        raw.to_string()
    } else {
        cwd.join(raw).display().to_string()
    })
}

fn add_directory(dirs: &mut Directories, directory: Option<PathBuf>) {
    if !dirs.contains(&directory) {
        dirs.push(directory);
    }
    if dirs.len() > 64 {
        *dirs = vec![None];
    }
}

/// Only numeric source is inert under arithmetic's recursive evaluation. Even
/// a bare variable can contain an array subscript that executes a substitution.
fn numeric_arithmetic(expression: &str) -> Result<(), &'static str> {
    if expression.bytes().all(|ch| ch.is_ascii_digit() || ch.is_ascii_whitespace()
        || b"()+-*/%<>=!&|^~?:,".contains(&ch))
    {
        Ok(())
    } else {
        Err("an unresolved arithmetic operand")
    }
}

/// Names whose every assignment in this script is numeric source: a number, `$?` or inert
/// arithmetic. A name any builtin can rebind, or a script that can rebind names indirectly, keeps
/// every name unknown.
fn numeric_names(tokens: &[ShellToken], loops: &[LoopBinding]) -> HashSet<String> {
    let counters = loops.iter()
        .filter(|binding| binding.values.iter().all(|value| value.bytes().all(|byte| byte.is_ascii_digit())))
        .map(|binding| binding.name.clone());
    let words: Vec<&str> = tokens.iter().filter_map(|token| match token {
        ShellToken::Word(word) => Some(word.as_str()),
        _ => None,
    }).collect();
    // A function body binds only when, and if, it is called.
    if words.iter().any(|word| matches!(*word,
        "eval" | "source" | "." | "declare" | "typeset" | "local" | "readonly" | "integer" | "let"
        | "function" | "coproc"))
        || tokens.windows(2).any(|pair| pair == [ShellToken::Operator('('), ShellToken::Operator(')')])
    {
        return counters.collect();
    }
    let assignments: Vec<(&str, &str)> = words.iter()
        .filter_map(|word| word.split_once('='))
        .filter(|(name, _)| is_shell_variable_name(name))
        .collect();
    let mut names: HashSet<String> = assignments.iter()
        .map(|(name, _)| name.to_string())
        .filter(|name| !words.iter().any(|word| word == name || *word == format!("-v{name}")
            || word.starts_with(&format!("{name}+=")) || word.starts_with(&format!("{name}["))))
        .chain(counters)
        .collect();
    loop {
        let known = names.clone();
        names.retain(|name| assignments.iter().filter(|(assigned, _)| assigned == name).all(|(_, value)| {
            let expression = value.strip_prefix("$((").and_then(|value| value.strip_suffix("))"));
            *value == "$?" || (!value.is_empty() && inert_arithmetic(expression.unwrap_or(value), &known, None).is_ok())
        }));
        if names.len() == known.len() {
            return names;
        }
    }
}

fn reads_operands(words: &[String]) -> bool {
    static SED_PRINT: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    match words {
        [name, args @ ..] if name == "sed" => {
            let print = SED_PRINT.get_or_init(|| {
                regex::Regex::new(r"^(?:\$\(\([^()]*\)\)|\$\{?\w+\}?|[0-9$,;{}pdq=!\s])+$").expect("valid sed pattern")
            });
            let program = args.iter().position(|arg| !arg.starts_with('-')).unwrap_or(args.len());
            args[..program].iter().all(|arg| matches!(arg.as_str(), "-n" | "-E" | "-r" | "-s" | "-u" | "-e" | "-ne"))
                && args.get(program).is_some_and(|script| print.is_match(script))
                && args[program + 1..].iter().all(|arg| !arg.starts_with('-'))
        }
        [name, ..] if matches!(name.as_str(), "echo" | "printf" | "cas") => false,
        [name, sub, ..] if name == "git" && sub == "commit" => false,
        _ => read_only_statement(words),
    }
}

fn inert_arithmetic(
    expression: &str,
    names: &HashSet<String>,
    values: Option<&HashMap<String, Vec<String>>>,
) -> Result<(), &'static str> {
    let bound = |name: &str| names.contains(name) && values.is_none_or(|values| {
        values.get(name).is_some_and(|known| !known.is_empty() && !known.contains(&format!("${name}")))
    });
    let identifier = |text: &str| text.find(|ch: char| ch != '_' && !ch.is_ascii_alphanumeric()).unwrap_or(text.len());
    let mut numeric = String::new();
    let mut rest = expression;
    while let Some(ch) = rest.chars().next() {
        if let Some(after) = ["$(date +%s)", "$(date -u +%s)"].iter().find_map(|date| rest.strip_prefix(date)) {
            numeric.push('0');
            rest = after;
            continue;
        }
        let reference = rest.strip_prefix("${")
            .and_then(|tail| tail.find('}').map(|end| (&tail[..end], &tail[end + 1..])))
            .or_else(|| rest.strip_prefix('$').map(|tail| tail.split_at(identifier(tail))))
            .or_else(|| (ch == '_' || ch.is_ascii_alphabetic()).then(|| rest.split_at(identifier(rest))));
        if let Some((_, after)) = reference.filter(|(name, _)| bound(name)) {
            numeric.push('0');
            rest = after;
            continue;
        }
        numeric.push(ch);
        rest = &rest[ch.len_utf8()..];
    }
    numeric_arithmetic(&numeric)
}

/// `test` receives expanded arguments as data; a captured shell exit status is
/// a known integer even though the token is a variable reference. Keep other
/// unknown operands conservative so `[[ ]]` and arithmetic evaluation still
/// fail closed.
fn numeric_test_operand(
    operand: &str,
    captured_status: &HashSet<String>,
    numeric: (&HashSet<String>, &HashMap<String, Vec<String>>),
) -> Result<(), &'static str> {
    if operand == "$?"
        || operand
            .strip_prefix('$')
            .is_some_and(|name| captured_status.contains(name))
    {
        Ok(())
    } else {
        inert_arithmetic(operand, numeric.0, Some(numeric.1))
    }
}

/// Validate arithmetic commands before their operators become shell scopes.
/// Use source positions: quoted/comment parentheses are ordinary word data.
fn arithmetic_commands(source: &str, lexed: &mut ShellLexed) -> Result<(), &'static str> {
    let mut index = 0;
    while index + 1 < lexed.tokens.len() {
        if lexed.tokens[index..index + 2] != [ShellToken::Operator('('), ShellToken::Operator('(')]
            || lexed.ends[index] + 1 != lexed.ends[index + 1]
        {
            index += 1;
            continue;
        }
        let start = lexed.ends[index + 1];
        let mut balance = 2;
        let mut closing = None;
        for end in index + 2..lexed.tokens.len() {
            match lexed.tokens[end] {
                ShellToken::Operator('(') => balance += 1,
                ShellToken::Operator(')') => {
                    balance -= 1;
                    if balance == 0 {
                        closing = Some(end);
                        break;
                    }
                }
                _ => {}
            }
        }
        let end = closing.ok_or("an unresolved arithmetic operand")?;
        let offset = lexed.ends[end];
        if lexed.tokens[end - 1] != ShellToken::Operator(')')
            || lexed.ends[end - 1] + 1 != offset
        {
            return Err("an unresolved arithmetic operand");
        }
        numeric_arithmetic(&source[start..offset - 2])?;
        // Numeric arithmetic has no filesystem effects. Leave the enclosing
        // command and its redirections in place for the ordinary collector.
        lexed.tokens.splice(index..=end, [ShellToken::Word("true".into())]);
        lexed.literals.splice(index..=end, [true]);
        lexed.ends.splice(index..=end, [offset]);
        index += 1;
    }
    Ok(())
}

/// Numeric comparisons evaluate both operands recursively, even when quoted.
/// Inspect a whole conditional before command separators split its &&/|| arms.
fn conditional_arithmetic(source: &str, lexed: &ShellLexed) -> Result<(), &'static str> {
    let raw = |index: usize| {
        let start = if index == 0 { 0 } else { lexed.ends[index - 1] };
        source[start..lexed.ends[index]].trim()
    };
    let arithmetic = |word: &str| matches!(word, "-eq" | "-ne" | "-lt" | "-gt" | "-le" | "-ge");
    let other_binary = |word: &str| matches!(word, "=" | "==" | "!=" | "=~" | "-nt" | "-ot" | "-ef");
    let mut index = 0;
    while index < lexed.tokens.len() {
        if !matches!(&lexed.tokens[index], ShellToken::Word(word) if word == "[[")
            || raw(index) != "[["
        {
            index += 1;
            continue;
        }
        // Any raw unquoted conditional is checked, including function and
        // coprocess bodies whose command prefixes this recognizer cannot prove.
        let end = (index + 1..lexed.tokens.len()).find(|&at| {
            matches!(&lexed.tokens[at], ShellToken::Word(word) if word == "]]") && raw(at) == "]]"
        }).ok_or("an unresolved conditional operand")?;
        let mut operand = true;
        let mut at = index + 1;
        while at < end {
            // Executable substitutions have their own conditional grammar.
            // The ordinary recursive collector checks their bodies separately.
            if matches!(lexed.tokens[at], ShellToken::Operator('('))
                && at > 0 && matches!(&lexed.tokens[at - 1],
                    ShellToken::Word(word) if word.ends_with('$'))
            {
                let close = substitution_end(source.as_bytes(), lexed.ends[at], 0)
                    .ok_or("an unresolved conditional operand")?;
                at = (at + 1..end).find(|&next| lexed.ends[next] == close + 1)
                    .ok_or("an unresolved conditional operand")?;
                operand = false;
            } else {
                match &lexed.tokens[at] {
                    ShellToken::Operator('&' | '|' | '(') => operand = true,
                    ShellToken::Operator(')') => operand = false,
                    ShellToken::Operator('<' | '>') if !operand => {
                        at += 1;
                        operand = false;
                    }
                    ShellToken::Word(word) => {
                        let binary_follows = at + 2 < end
                            && matches!(&lexed.tokens[at + 1], ShellToken::Word(next)
                                if arithmetic(next) || other_binary(next))
                            && !matches!(lexed.tokens[at + 2], ShellToken::Operator('&' | '|' | ')'));
                        if operand && raw(at) == "!" && !binary_follows {
                            // Conditional negation, not an operand.
                        } else if operand && word.len() == 2 && word.starts_with('-')
                            && !word.as_bytes()[1].is_ascii_digit() && !binary_follows
                        {
                            at += 1; // An ordinary unary test consumes its data operand.
                            operand = false;
                        } else if !operand && arithmetic(word) {
                            let (Some(ShellToken::Word(left)), Some(ShellToken::Word(right))) =
                                (lexed.tokens.get(at - 1), lexed.tokens.get(at + 1).filter(|_| at + 1 < end))
                            else { return Err("an unresolved conditional operand"); };
                            numeric_arithmetic(left)?;
                            numeric_arithmetic(right)?;
                            at += 1;
                            operand = false;
                        } else if !operand && other_binary(word) {
                            at += 1; // String/file comparisons do not reevaluate arithmetic.
                            operand = false;
                        } else {
                            operand = false;
                        }
                    }
                    _ => {}
                }
            }
            at += 1;
        }
        index = end + 1;
    }
    Ok(())
}

/// Parameter syntax comes from the lexer's original source spans, never
/// cooked words that have lost the distinction between data and expansion.
fn parameter_arithmetic(body: &str) -> Result<(), &'static str> {
    if matches!(body, "!" | "#") { return Ok(()); } // PID/count, not indirection.
    if let Some(target) = body.strip_prefix('!') {
        numeric_arithmetic(target)?;
        // Even a numeric parameter name reads an unknown value as syntax.
        return Err("an unresolved indirect parameter");
    }
    let body = body.strip_prefix('#').unwrap_or(body);
    let mut name = body.bytes().take_while(|ch| ch.is_ascii_alphanumeric() || *ch == b'_').count();
    if name == 0 && body.as_bytes().first().is_some_and(|ch| b"@*?$-".contains(ch)) {
        name = 1;
    }
    if name == 0 { return Err("an unresolved parameter operand"); }
    let mut rest = &body[name..];
    while let Some(subscript) = rest.strip_prefix('[') {
        let end = subscript.find(']').ok_or("an unresolved parameter operand")?;
        let index = &subscript[..end];
        if !matches!(index, "@" | "*") { numeric_arithmetic(index)?; }
        rest = &subscript[end + 1..];
    }
    if let Some(position) = rest.strip_prefix(':') {
        // The four default-value operators do not evaluate arithmetic.
        if !position.starts_with(['-', '+', '=', '?']) {
            numeric_arithmetic(position)?;
        }
    } else if !rest.is_empty() && !rest.starts_with(['-', '+', '=', '?', '/', '#', '%']) {
        return Err("an unresolved parameter operand");
    }
    Ok(())
}

/// Extract executable substitutions from a shell word. Arithmetic operands
/// must be numeric source, never values obtained from shell expansion.
fn substitution_bodies(
    word: &str,
    numeric: (&HashSet<String>, Option<&HashMap<String, Vec<String>>>),
) -> Result<Vec<String>, &'static str> {
    let bytes = word.as_bytes();
    let mut bodies = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let bracket = bytes.get(index..index + 2) == Some(b"$[");
        let prefix = if bytes.get(index..index + 3) == Some(b"$((") {
            Some(3)
        } else if bracket {
            Some(2)
        } else {
            None
        };
        if let Some(prefix) = prefix {
            // Arithmetic has different comment/quote rules across shells.
            // Recognize only plain balanced spans, without shell lexing.
            let mut parentheses = 0;
            let mut brackets = 0;
            let mut end = None;
            for (offset, &byte) in bytes.iter().enumerate().skip(index + prefix) {
                match byte {
                    b'#' | b'\n' | b'\r' | b'\'' | b'"' | b'`' | b'\\' => {
                        return Err("an unresolved arithmetic operand");
                    }
                    b'(' => parentheses += 1,
                    b')' if parentheses > 0 => parentheses -= 1,
                    b')' => {
                        if !bracket && bytes.get(offset + 1) == Some(&b')') {
                            end = Some(offset + 1);
                        }
                        break;
                    }
                    b'[' if bracket => brackets += 1,
                    b']' if bracket && brackets > 0 => brackets -= 1,
                    b']' if bracket => {
                        if parentheses == 0 { end = Some(offset); }
                        break;
                    }
                    _ => {}
                }
            }
            if let Some(end) = end {
                let operand_end = if bracket { end } else { end - 1 };
                inert_arithmetic(&word[index + prefix..operand_end], numeric.0, numeric.1)?;
                index = end + 1;
                continue;
            }
            if bracket {
                return Err("an unresolved arithmetic operand");
            }
            // An unmatched $(( is a command substitution containing a
            // subshell, so retain the ordinary executable-effects path.
        }
        if bytes.get(index..index + 2) == Some(b"$(") {
            let literal_heredoc = literal_cat_heredoc_end(&word[index..]);
            let end = match literal_heredoc {
                Some(end) => index + end,
                None => substitution_end(bytes, index + 2, 0)
                    .ok_or("an unresolved shell payload")?,
            };
            // Other nested heredocs may execute expansions before cat (or an
            // interpreter) sees the body. Never discard those effects as data.
            if literal_heredoc.is_none()
                && !heredoc_delimiters(&word[index + 2..end]).is_empty()
            {
                return Err("an unresolved shell payload");
            }
            bodies.push(word[index + 2..end].to_owned());
            index = end + 1;
        } else if bytes[index] == b'\\' && matches!(bytes.get(index + 1), Some(b'`' | b'\\')) {
            // The lexer keeps a double-quoted word's source spelling: `\`` is a
            // literal backtick, and `\\` leaves the next backtick executable.
            index += 2;
        } else if bytes[index] == b'`' {
            let start = index + 1;
            index = start;
            while index < bytes.len() && bytes[index] != b'`' {
                index += if bytes[index] == b'\\' { 2 } else { 1 };
            }
            if index >= bytes.len() {
                return Err("an unresolved shell payload");
            }
            bodies.push(backquote_body(&word[start..index]));
            index += 1;
        } else {
            index += 1;
        }
    }
    Ok(bodies)
}

/// Backquotes remove one escape layer before parsing their command, even
/// inside its quotes. Other backslashes must survive for the inner parser.
pub(super) fn backquote_body(source: &str) -> String {
    let mut body = String::with_capacity(source.len());
    let mut chars = source.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' && chars.peek().is_some_and(|next| matches!(next, '`' | '\\' | '$')) {
            body.push(chars.next().unwrap());
        } else {
            body.push(ch);
        }
    }
    body
}

/// Heredoc quotes are data, but escaped markers are inert. Remove shell
/// line continuations, then pass only complete, unescaped expansions through
/// the ordinary substitution/arithmetic checks without rewriting their source.
fn heredoc_substitution_bodies(body: &str, delimiter: &HeredocDelimiter) -> Result<Vec<String>, &'static str> {
    let mut logical = String::new();
    let mut chars = body.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' && chars.peek() == Some(&'\n') {
            chars.next();
            continue;
        }
        logical.push(ch);
        if ch == '\\' && let Some(next) = chars.next() {
            logical.push(next);
        }
    }
    // A joined terminator ends the real heredoc before the line-based
    // extractor expects. Its remaining text may be executable shell source.
    if logical.lines().any(|line| {
        let line = line.trim_end_matches('\r');
        let line = if delimiter.strip_leading_tabs { line.trim_start_matches('\t') } else { line };
        line == delimiter.value
    }) {
        return Err("an unresolved shell payload");
    }
    let bytes = logical.as_bytes();
    let mut bodies = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\' {
            index += 2;
            continue;
        }
        if bytes.get(index..index + 2) == Some(b"${") {
            let tail = &logical[index + 2..];
            let end = tail.find('}').ok_or("an unresolved parameter operand")?;
            parameter_arithmetic(&tail[..end])?;
            index += 2; // Nested parameter expansions retain their own checks.
            continue;
        }
        let end = if bytes.get(index..index + 2) == Some(b"$(") {
            literal_cat_heredoc_end(&logical[index..])
                .map(|end| index + end)
                .or_else(|| substitution_end(bytes, index + 2, 0))
        } else if bytes.get(index..index + 2) == Some(b"$[") {
            logical[index + 2..].find(']').map(|end| index + 2 + end)
        } else if bytes[index] == b'`' {
            let mut end = index + 1;
            while end < bytes.len() && bytes[end] != b'`' {
                end += if bytes[end] == b'\\' { 2 } else { 1 };
            }
            (end < bytes.len()).then_some(end)
        } else {
            index += 1;
            continue;
        };
        let end = end.ok_or("an unresolved shell payload")?;
        bodies.extend(substitution_bodies(&logical[index..=end], (&HashSet::new(), None))?);
        index = end + 1;
    }
    Ok(bodies)
}

/// Closing `)` of exactly `$(cat <<'WORD'\n...\nWORD\n)` (also double
/// quoted delimiters and <<-). No options, redirects or extra commands are
/// accepted. The quoted body cannot expand, so its quotes/parentheses are data.
/// This only finds the boundary; callers still treat the output as dynamic
/// when used as an executable, shell program, directory or write target.
pub(super) fn literal_cat_heredoc_end(word: &str) -> Option<usize> {
    let newline = word.find('\n')?;
    let header = word.get(2..newline)?;
    if !word.starts_with("$(") {
        return None;
    }
    let header = header.trim_matches([' ', '\t']);
    let delimiter = header.strip_prefix("cat")?.trim_start_matches([' ', '\t']);
    let delimiter = delimiter.strip_prefix("<<")?;
    let strip_tabs = delimiter.starts_with('-');
    let delimiter = delimiter.strip_prefix('-').unwrap_or(delimiter).trim_start_matches([' ', '\t']);
    let quote = *delimiter.as_bytes().first()?;
    if !matches!(quote, b'\'' | b'"') {
        return None;
    }
    let delimiter = delimiter.strip_prefix(char::from(quote))?.strip_suffix(char::from(quote))?;
    if delimiter.is_empty() || !delimiter.bytes().all(|ch| ch.is_ascii_alphanumeric() || ch == b'_') {
        return None;
    }
    let mut offset = newline + 1;
    for line in word[offset..].split_inclusive('\n') {
        let candidate = line.strip_suffix('\n').unwrap_or(line);
        let candidate = if strip_tabs { candidate.trim_start_matches('\t') } else { candidate };
        offset += line.len();
        if candidate == delimiter {
            let closing = word[offset..].trim_start_matches([' ', '\t']);
            return closing.starts_with(')').then_some(word.len() - closing.len());
        }
    }
    None
}

/// Marks each token that belongs to a redirect rather than the command: its
/// filename, and a numbered or named descriptor in front of it. Bash runs `>out touch /x` as
/// `touch /x`, so neither may be mistaken for the executable or an operand.
fn redirect_words(tokens: &[ShellToken]) -> Vec<bool> {
    let redirect = |token: Option<&ShellToken>| matches!(token, Some(ShellToken::Operator('<' | '>')));
    let mut marked = vec![false; tokens.len()];
    let mut index = 0;
    while index < tokens.len() {
        if !redirect(tokens.get(index)) {
            if let ShellToken::Word(word) = &tokens[index]
                && is_redirect_descriptor(word, tokens.get(index + 1))
            {
                marked[index] = true;
            }
            index += 1;
            continue;
        }
        while matches!(tokens.get(index), Some(ShellToken::Operator('<' | '>' | '&' | '|'))) {
            index += 1;
        }
        if matches!(tokens.get(index), Some(ShellToken::Word(_))) {
            marked[index] = true;
            index += 1;
        }
    }
    marked
}

/// Whether this operator continues a redirect, as in `>&` and `>|`. The next word
/// is that redirect's filename, so it is not in command position and cannot be a
/// keyword. Bash runs `>case touch in /outside/p` as `touch in /outside/p`.
fn after_redirect(previous: Option<(char, usize)>, end: usize) -> bool {
    matches!(previous, Some(('<' | '>', at)) if at + 1 == end)
}

/// Resolve a substitution with the ordinary shell lexer. Only real operator
/// tokens can close it: quoted/comment text and case-pattern ')' are data.
pub(super) fn substitution_end(bytes: &[u8], index: usize, depth: usize) -> Option<usize> {
    if depth > 8 { return None; }
    let source = std::str::from_utf8(bytes.get(index..)?).ok()?;
    let projected = shell_command_projection(source, true);
    let lexed = factory_shell_lex(&projected, ShellProjection::FilesystemEffects, depth);
    enum Phase {
        Word,
        In,
        Pattern { started: bool, parentheses: usize },
        Body,
    }
    struct Case { level: usize, phase: Phase }
    let mut cases: Vec<Case> = Vec::new();
    let mut level = 0;
    let mut arithmetic = vec![false];
    let mut command_start = true;
    let mut previous_operator = None;
    let mut start = 0;
    for (token, &end) in lexed.tokens.iter().zip(&lexed.ends) {
        let raw = source.get(start..end)?.trim();
        start = end;
        let keyword = |word: &str| raw == word;
        let previous = previous_operator;
        previous_operator = match token {
            ShellToken::Operator(ch) => Some((*ch, end)),
            _ => None,
        };
        let mut handled = false;
        let mut close_case = false;
        if let Some(case) = cases.last_mut().filter(|case| case.level == level && !arithmetic[level]) {
            match (&mut case.phase, token) {
                (Phase::Word, ShellToken::Word(_)) => {
                    case.phase = Phase::In;
                    handled = true;
                }
                (Phase::In, ShellToken::Word(word)) => {
                    if word == "in" && keyword(word) {
                        case.phase = Phase::Pattern { started: false, parentheses: 0 };
                    }
                    handled = true;
                }
                (Phase::Pattern { started, .. }, ShellToken::Word(word)) => {
                    close_case = !*started && word == "esac" && keyword(word);
                    *started = true;
                    handled = true;
                }
                (Phase::Pattern { started, parentheses }, ShellToken::Operator('(')) => {
                    if *started { *parentheses += 1; }
                    *started = true;
                    handled = true;
                }
                (Phase::Pattern { parentheses, .. }, ShellToken::Operator(')')) => {
                    if *parentheses > 0 {
                        *parentheses -= 1;
                    } else {
                        case.phase = Phase::Body;
                        command_start = true;
                    }
                    handled = true;
                }
                (Phase::Body, ShellToken::Word(word))
                    if command_start && word == "esac" && keyword(word) => close_case = true,
                (Phase::Body, ShellToken::Operator(';' | '&'))
                    if previous == Some((';', end - 1))
                        && matches!(source.as_bytes().get(end.saturating_sub(2)..end), Some(b";;" | b";&")) =>
                {
                    case.phase = Phase::Pattern { started: false, parentheses: 0 };
                    handled = true;
                }
                _ => {}
            }
        }
        if close_case {
            cases.pop();
            command_start = false;
            continue;
        }
        if handled { continue; }
        match token {
            ShellToken::Word(word) => {
                if command_start && !arithmetic[level] && word == "case" && keyword(word) {
                    cases.push(Case { level, phase: Phase::Word });
                }
                command_start = command_start && keyword(word)
                    && matches!(word.as_str(), "if" | "then" | "else" | "elif" | "while" | "until" | "do" | "!" | "{");
            }
            ShellToken::Operator('(') => {
                let at = end - 1;
                let dollar = at > 0 && source.as_bytes().get(at - 1) == Some(&b'$');
                arithmetic.push(if at == 0 { true } else if dollar {
                    source.as_bytes().get(at + 1) == Some(&b'(')
                } else { arithmetic[level] });
                level += 1;
                command_start = true;
            }
            ShellToken::Operator(')') if level > 0 => {
                arithmetic.pop();
                level -= 1;
                command_start = false;
            }
            ShellToken::Operator(')') => {
                return (cases.is_empty() && lexed.unresolved_at.is_none_or(|at| at >= end))
                    .then_some(index + end - 1);
            }
            ShellToken::Operator('<' | '>') => command_start = false,
            ShellToken::Operator(';' | '|' | '&') => command_start = !after_redirect(previous, end),
            _ => {}
        }
    }
    None
}

/// What a token means to the enclosing `case`. Code keeps its ordinary handling.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CaseSyntax {
    Code,
    /// Pattern text, which runs nothing.
    Hidden,
    /// The `)` that opens an arm, which is not a subshell's end.
    FirstArm,
    NextArm,
    Esac,
}

/// Classify `case` syntax, so that a pattern's `)` closes no scope and its words
/// run no command. Everything an arm guards stays code. A pattern that can execute
/// something when matched (a substitution, or anything else this cannot read) and
/// an unterminated `case` are refused, like any payload this cannot resolve.
fn case_syntax(source: &str, lexed: &ShellLexed) -> Result<Vec<CaseSyntax>, &'static str> {
    enum Phase {
        Subject,
        In,
        Pattern { started: bool, first: bool },
        Body,
    }
    struct Case {
        level: usize,
        phase: Phase,
    }
    let mut syntax = vec![CaseSyntax::Code; lexed.tokens.len()];
    let mut cases: Vec<Case> = Vec::new();
    let mut level = 0;
    let mut command_start = true;
    let mut previous_operator = None;
    let mut start = 0;
    for (index, (token, &end)) in lexed.tokens.iter().zip(&lexed.ends).enumerate() {
        // A quoted keyword is an ordinary word, as in substitution_end.
        let raw = source.get(start..end).unwrap_or("").trim();
        start = end;
        let previous = previous_operator;
        previous_operator = match token {
            ShellToken::Operator(ch) => Some((*ch, end)),
            _ => None,
        };
        if let Some(case) = cases.last_mut().filter(|case| case.level == level) {
            match (&mut case.phase, token) {
                (Phase::Subject, ShellToken::Word(_)) => {
                    case.phase = Phase::In;
                    continue;
                }
                (Phase::In, ShellToken::Word(word)) => {
                    if word == "in" && raw == word {
                        case.phase = Phase::Pattern { started: false, first: true };
                    }
                    continue;
                }
                (Phase::Pattern { started, first }, ShellToken::Word(word)) => {
                    if !*started && word == "esac" && raw == word {
                        // With no arm there is no entry to restore.
                        syntax[index] = if *first { CaseSyntax::Hidden } else { CaseSyntax::Esac };
                        cases.pop();
                        command_start = false;
                        continue;
                    }
                    // Words in a pattern are joined by `|`. Two in a row are a command
                    // this has misread, and must never be hidden as pattern text.
                    let after_word = index > 0
                        && syntax[index - 1] == CaseSyntax::Hidden
                        && matches!(lexed.tokens[index - 1], ShellToken::Word(_));
                    if after_word || word.contains(['`', '$']) {
                        return Err("an unresolved shell payload");
                    }
                    *started = true;
                    syntax[index] = CaseSyntax::Hidden;
                    continue;
                }
                (Phase::Pattern { started, .. }, ShellToken::Operator('(')) => {
                    if *started {
                        return Err("an unresolved shell payload");
                    }
                    *started = true;
                    syntax[index] = CaseSyntax::Hidden;
                    continue;
                }
                (Phase::Pattern { started: true, .. }, ShellToken::Operator('|')) => {
                    syntax[index] = CaseSyntax::Hidden;
                    continue;
                }
                (Phase::Pattern { started: true, first }, ShellToken::Operator(')')) => {
                    syntax[index] = if *first { CaseSyntax::FirstArm } else { CaseSyntax::NextArm };
                    case.phase = Phase::Body;
                    command_start = true;
                    continue;
                }
                (Phase::Pattern { started: false, .. }, ShellToken::Operator(';' | '&')) => continue,
                (Phase::Pattern { .. }, _) => return Err("an unresolved shell payload"),
                (Phase::Body, ShellToken::Word(word))
                    if command_start && word == "esac" && raw == word =>
                {
                    syntax[index] = CaseSyntax::Esac;
                    cases.pop();
                    command_start = false;
                    continue;
                }
                (Phase::Body, ShellToken::Operator(';' | '&'))
                    if previous == Some((';', end - 1))
                        && matches!(source.as_bytes().get(end.saturating_sub(2)..end), Some(b";;" | b";&")) =>
                {
                    case.phase = Phase::Pattern { started: false, first: false };
                    continue;
                }
                _ => {}
            }
        }
        match token {
            ShellToken::Word(word) => {
                if command_start && word == "case" && raw == word {
                    cases.push(Case { level, phase: Phase::Subject });
                }
                command_start = command_start
                    && raw == word
                    && matches!(word.as_str(), "if" | "then" | "else" | "elif" | "while" | "until" | "do" | "!" | "{");
            }
            ShellToken::Operator('(') => {
                level += 1;
                command_start = true;
            }
            ShellToken::Operator(')') => {
                // A stray close stays for the caller's scope check to refuse.
                level = level.saturating_sub(1);
                command_start = false;
            }
            ShellToken::Operator('<' | '>') => command_start = false,
            ShellToken::Operator(';' | '|' | '&') => command_start = !after_redirect(previous, end),
            _ => {}
        }
    }
    if cases.is_empty() { Ok(syntax) } else { Err("an unmatched shell scope") }
}

/// A statement's words without its redirects.
fn command_words(statement: &[ShellToken]) -> Vec<String> {
    let redirects = redirect_words(statement);
    statement.iter().enumerate().filter_map(|(at, token)| match token {
        ShellToken::Word(word) if !redirects[at] => Some(word.clone()),
        _ => None,
    }).collect()
}

fn bind_alternatives(values: &mut HashMap<String, Vec<String>>, name: &str, expanded: Vec<String>, may_skip: bool) {
    if !may_skip {
        values.insert(name.into(), expanded);
        return;
    }
    let previous = values.entry(name.into()).or_insert_with(|| vec![format!("${name}")]);
    for value in expanded {
        if !previous.contains(&value) {
            previous.push(value);
        }
    }
    if previous.len() > 64 {
        *previous = vec![format!("${name}")];
    }
}

/// Identifiers the raw script names other than as a `$NAME` or `${NAME}` reference, including
/// quoted, comment and heredoc text. A `${NAME=...}` or `${NAME:=...}` default assigns, so it
/// names its name.
fn mentioned_names(script: &str) -> HashSet<&str> {
    let bytes = script.as_bytes();
    let identifier = |at: usize| bytes.get(at).is_some_and(|byte| *byte == b'_' || byte.is_ascii_alphanumeric());
    let mut mentions = HashSet::new();
    let mut at = 0;
    while at < bytes.len() {
        if !identifier(at) {
            at += 1;
            continue;
        }
        let start = at;
        while identifier(at) {
            at += 1;
        }
        let (before, after) = (&script[..start], &script[at..]);
        let reference = before.ends_with('$')
            || (before.ends_with("${") && !after.starts_with('=') && !after.starts_with(":="));
        if !bytes[start].is_ascii_digit() && !reference {
            mentions.insert(&script[start..at]);
        }
    }
    mentions
}

/// Raw text that may define `name`: `NAME=`, `NAME+=`, `NAME[`, an fd
/// redirection's `{NAME}` or a `${NAME=...}` / `${NAME:=...}` default,
/// anywhere in the script.
fn definitions(script: &str, name: &str) -> usize {
    let identifier = |ch: char| ch == '_' || ch.is_ascii_alphanumeric();
    script.match_indices(name).filter(|&(at, _)| {
        let (before, after) = (&script[..at], &script[at + name.len()..]);
        if before.ends_with(identifier) || after.starts_with(identifier) {
            return false;
        }
        (before.ends_with('{') && !before.ends_with("${") && after.starts_with('}'))
            || (before.ends_with("${") && (after.starts_with('=') || after.starts_with(":=")))
            || (!before.ends_with(['$', '{']) && (after.starts_with(['=', '[']) || after.starts_with("+=")))
    }).count()
}

/// The references the lexer recorded inside token `index`.
fn token_references<'a>(references: &'a [ShellReference], ends: &[usize], index: usize) -> Vec<&'a ShellReference> {
    let span = index.checked_sub(1).map_or(0, |before| ends[before])..ends[index];
    references.iter().filter(|reference| span.contains(&reference.at)).collect()
}

/// Characters an unquoted reference may expand to: none splits or globs.
fn safe_character(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || "_./@+:,=-".contains(ch)
}

/// A word with each recorded reference replaced by its binding. Every
/// reference must be bound, an unquoted one outside an assignment only to
/// safe characters, and the result must hold no other expansion.
fn substitute(word: &str, references: &[&ShellReference], bindings: &Bindings, assignment: bool) -> Option<String> {
    let mut resolved = word.to_string();
    for reference in references.iter().rev() {
        let (value, _) = bindings.get(&reference.name).filter(|(_, from)| reference.at >= *from)?;
        let spelled = word.get(reference.word.clone())?;
        if (spelled != format!("${}", reference.name) && spelled != format!("${{{}}}", reference.name))
            || !(assignment || reference.quoted || value.chars().all(safe_character))
        {
            return None;
        }
        resolved.replace_range(reference.word.clone(), value);
    }
    (!references.is_empty() && !resolved.contains(['$', '`'])).then_some(resolved)
}

/// Names bash sets, reads or treats specially: the clean `env -i bash --noprofile --norc -c
/// 'compgen -v'` sets of Bash 5.3 and 3.2, [`ENVIRONMENT_DIRECTORIES`] and the variables bash
/// reads. Assigning any of them anywhere leaves the script without literal bindings.
pub(super) const PROTECTED_NAMES: &[&str] = &[
    "BASH", "BASHOPTS", "BASHPID", "BASH_ALIASES", "BASH_ARGC", "BASH_ARGV", "BASH_ARGV0", "BASH_CMDS",
    "BASH_COMMAND", "BASH_ENV", "BASH_EXECUTION_STRING", "BASH_LINENO", "BASH_LOADABLES_PATH",
    "BASH_MONOSECONDS", "BASH_REMATCH", "BASH_SOURCE", "BASH_SUBSHELL", "BASH_VERSINFO", "BASH_VERSION",
    "CAS_CLONE_PATH", "CDPATH", "COMP_WORDBREAKS", "DIRSTACK", "ENV", "EPOCHREALTIME", "EPOCHSECONDS",
    "EUID", "EXECIGNORE", "FUNCNAME", "GLOBIGNORE", "GROUPS", "HISTCMD", "HOME", "HOSTNAME", "HOSTTYPE",
    "IFS", "LINENO", "MACHTYPE", "OLDPWD", "OPTARG", "OPTERR", "OPTIND", "OSTYPE", "PATH", "PIPESTATUS",
    "POSIXLY_CORRECT", "PPID", "PS4", "PWD", "RANDOM", "SECONDS", "SHELL", "SHELLOPTS", "SHLVL", "SRANDOM",
    "TERM", "UID", "_",
];

/// Builtins that run code the guard does not see, or change aliases, options
/// or command lookup, so any name may change.
const OPAQUE_BUILTINS: &[&str] = &["eval", "source", ".", "trap", "alias", "enable", "hash", "shopt", "coproc"];

/// Builtins that assign the names their arguments spell.
const ASSIGNING_BUILTINS: &[&str] = &[
    "declare", "typeset", "local", "export", "readonly", "unset", "read", "mapfile", "readarray", "getopts",
    "let", "for", "select",
];

/// What a script proves about its names before any write decision uses them.
struct ScriptBindings {
    /// Values from plain literal assignments, or `None` when any statement is
    /// outside the supported grammar.
    bindings: Option<Bindings>,
    /// The bound names that may also name a program or a shell payload. The
    /// guards that judge programs read a command's own words, not these
    /// bindings, so only the first run of assignments, in a script that
    /// assigns nothing else, counts.
    programs: Option<HashSet<String>>,
    /// `for` loops over literal words; none under an unsupported statement.
    loops: Vec<LoopBinding>,
    /// No statement can change a name the script does not spell: a name it
    /// never mentions keeps its inherited value.
    stable: bool,
    /// A background job runs somewhere in the script.
    background: bool,
}

/// `for NAME in WORD...`, where nothing else in the body sets `NAME`.
struct LoopBinding {
    name: String,
    values: Vec<String>,
    /// Arithmetic may step a numeric value, so it names no path.
    counter: bool,
    /// Token range from `do` to its `done`.
    body: std::ops::Range<usize>,
}

fn is_block_keyword(word: &str) -> bool {
    matches!(word, "if" | "then" | "else" | "elif" | "while" | "until" | "for" | "select" | "case" | "do" | "!" | "time")
}

/// The script's text without quoted-delimiter heredoc bodies: those are data
/// here, whatever a child reading them does. An expanding body stays, because
/// `${NAME:=value}` in it assigns in this shell.
fn parent_text(script: &str, source: &str) -> String {
    let mut text = source.to_string();
    for heredoc in shell_heredocs(script).iter().filter(|heredoc| !heredoc.delimiter.literal_body) {
        text.push('\n');
        text.push_str(heredoc.text);
    }
    text
}

/// Whether `source` holds an ANSI-C quoted `$'...'` word. A `$` that ends a
/// quoted pattern, as in `'^a$'`, is not one. Quotes that nest inside a
/// substitution are not tracked, so there any `$'` counts.
fn ansi_quoted(source: &str) -> bool {
    if !source.contains("$'") || (source.contains('"') && (source.contains("$(") || source.contains('`'))) {
        return source.contains("$'");
    }
    let (mut quote, mut previous) = (None, '\n');
    let mut chars = source.chars().peekable();
    while let Some(ch) = chars.next() {
        match (quote, ch) {
            (Some('#'), '\n') => quote = None,
            (Some('\''), '\'') | (Some('"'), '"') => quote = None,
            (None | Some('"'), '\\') => { chars.next(); }
            (None, '$') if chars.peek() == Some(&'\'') => return true,
            (None, '\'' | '"') => quote = Some(ch),
            (None, '#') if previous.is_whitespace() || ";&|()".contains(previous) => quote = Some('#'),
            _ => {}
        }
        previous = ch;
    }
    false
}

/// The one binding source for write, delete, link, executable and directory decisions. A statement
/// made only of `NAME=value` words binds when it runs unconditionally in this shell: outside every
/// block, subshell and pipeline, and first in its `&&` list or after only such assignments. The
/// binding holds from the end of that statement. A value is raw safe text or one whole quoted
/// literal, which may reference names already bound, and the script defines each bound name
/// nowhere else. Every statement is then checked on its resolved words: a builtin that may assign
/// a bound name drops it, and one whose names are not spelled, a command word that does not
/// resolve to a path or a protected name leaves no binding. With a background job only `;` or
/// newline joins assignments, so none is itself backgrounded. An unmodified safe `HOME` stays
/// bound without a background job; the initial `PWD` binds only before the first other statement.
fn literal_bindings(script: &str, source: &str, lexed: &ShellLexed, home: Option<String>, pwd: Option<String>)
    -> ScriptBindings
{
    let tokens = &lexed.tokens;
    let words = |range: std::ops::Range<usize>| -> Vec<(usize, &str)> {
        range.filter_map(|index| match &tokens[index] {
            ShellToken::Word(word) => Some((index, word.as_str())),
            _ => None,
        }).collect()
    };
    let raw = |index: usize| source[index.checked_sub(1).map_or(0, |before| lexed.ends[before])..lexed.ends[index]].trim_start();
    let background = (0..tokens.len()).any(|at| lone_operator(tokens, source, &lexed.ends, at) == Some('&'));
    let text = parent_text(script, source);
    // Arithmetic elsewhere is refused unless every name in it is numeric.
    let arithmetic = text.contains("((") || text.contains("$[");
    let counts = |value: &str| arithmetic && value.bytes().all(|byte| byte.is_ascii_digit());
    let home = home.filter(|_| !background);
    let safe = |value: &String| value.starts_with('/') && value.chars().all(safe_character);
    let mut bindings: Bindings = [("HOME", home), ("PWD", pwd)].into_iter()
        .filter_map(|(name, value)| Some((name.to_string(), (value.filter(safe)?, 0))))
        .collect();
    let assign = |range: std::ops::Range<usize>, bindings: &Bindings| -> Option<Bindings> {
        let mut staged = bindings.clone();
        let holds_from = lexed.ends[range.end - 1];
        for (index, word) in words(range) {
            let (name, _) = word.split_once('=')?;
            if !is_shell_variable_name(name) || matches!(name, "REPLY" | "MAPFILE") || definitions(&text, name) != 1 {
                return None;
            }
            // Raw safe text or one whole quoted literal. Raw and double-quoted
            // text may reference a name that is already bound.
            let value = raw(index).strip_prefix(name)?.strip_prefix('=')?;
            let (inner, quote) = match value.as_bytes().first() {
                Some(b'\'') => (value.strip_prefix('\'')?.strip_suffix('\'')?, Some('\'')),
                Some(b'"') => (value.strip_prefix('"')?.strip_suffix('"')?, Some('"')),
                _ => (value, None),
            };
            let offset = inner.as_ptr() as usize - source.as_ptr() as usize;
            let references = token_references(&lexed.references, &lexed.ends, index);
            let mut at = 0;
            while let Some(ch) = inner[at..].chars().next() {
                match references.iter().find(|reference| reference.at == offset + at) {
                    Some(reference) if quote != Some('\'') && staged.contains_key(&reference.name) => {
                        at += reference.word.len();
                    }
                    _ if safe_character(ch)
                        || (quote.is_some() && !ch.is_control() && !"'\"$`\\!".contains(ch)) => at += ch.len_utf8(),
                    _ => return None,
                }
            }
            let resolved = match references.is_empty() {
                true => word.to_string(),
                false => substitute(word, &references, &staged, true)?,
            };
            let value = resolved.strip_prefix(&format!("{name}="))
                .filter(|value| !value.is_empty() && !value.starts_with(['-', '~']) && !counts(value))?;
            // Later words of this statement already see the value.
            staged.insert(name.to_string(), (value.to_string(), 0));
        }
        for (name, (_, from)) in &mut staged {
            if !bindings.contains_key(name) {
                *from = holds_from;
            }
        }
        Some(staged)
    };
    // Blocks and subshells open before each statement. A word that only might
    // open one counts, and a closer without its opener ends the search.
    let mut blocks = 0usize;
    let mut parens = 0usize;
    let mut unconditional = true;
    let mut leading: Option<HashSet<String>> = None;
    let mut start = 0;
    while start < tokens.len() {
        let end = (start..tokens.len()).find(|at| matches!(tokens[*at], ShellToken::Operator(_))).unwrap_or(tokens.len());
        let and_then = tokens.get(end) == Some(&ShellToken::Operator('&'))
            && tokens.get(end + 1) == Some(&ShellToken::Operator('&'));
        let ends_list = matches!(tokens.get(end), None | Some(ShellToken::Operator(';')));
        let mut assigned = false;
        if start < end {
            // A trailing `&` would background the whole `&&` list.
            if unconditional && blocks == 0 && parens == 0 && (ends_list || (and_then && !background))
                && let Some(staged) = assign(start..end, &bindings)
            {
                bindings = staged;
                assigned = true;
            }
            if !assigned {
                bindings.remove("PWD");
                leading.get_or_insert_with(|| bindings.keys().cloned().collect());
            }
            // A redirect's filename opens and closes nothing.
            let mut command_word = start == 0 || !matches!(tokens[start - 1], ShellToken::Operator('<' | '>'));
            for (index, word) in words(start..end) {
                let plain = raw(index) == word;
                match word {
                    "{" if plain => blocks += 1,
                    "if" | "while" | "until" | "for" | "select" | "case" if plain && command_word => blocks += 1,
                    "fi" | "done" | "esac" | "}" if plain && command_word => match blocks.checked_sub(1) {
                        Some(open) => blocks = open,
                        None => blocks = usize::MAX / 2,
                    },
                    _ => {}
                }
                command_word = plain && command_word && (word == "{" || is_block_keyword(word));
            }
        }
        match tokens.get(end) {
            Some(ShellToken::Operator('(')) => parens += 1,
            Some(ShellToken::Operator(')')) => parens = parens.saturating_sub(1),
            _ => {}
        }
        unconditional = match tokens.get(end) {
            // Newlines after `|`, `||` or `&&` continue that list.
            Some(ShellToken::Operator(';')) => start < end || unconditional
                || (0..end).rev().find(|&at| tokens[at] != ShellToken::Operator(';')).is_some_and(|at| {
                    matches!(tokens[at], ShellToken::Operator(')'))
                        || lone_operator(tokens, source, &lexed.ends, at) == Some('&')
                }),
            Some(ShellToken::Operator('&')) if and_then => assigned,
            _ => false,
        };
        start = end + 1 + usize::from(and_then);
    }
    bindings.remove("PWD");
    let mut loops = literal_loops(tokens, lexed, &raw);
    loops.retain(|binding| definitions(&text, &binding.name) == 0);
    for binding in &mut loops {
        binding.counter = binding.values.iter().any(|value| counts(value));
    }
    // Text the lexer cannot settle may assign anything.
    let mut opaque = ansi_quoted(source) || ["\\\n", "\r"].iter().any(|part| text.contains(part))
        || (text.len() > source.len() && text[source.len()..].contains("$'"));
    let mut assigning = PROTECTED_NAMES.iter().any(|name| definitions(&text, name) > 0);
    let mut plain = !["$'", "\\\n", "\r", "((", "$["].iter().any(|part| script.contains(part))
        && !PROTECTED_NAMES.iter().any(|name| definitions(script, name) > 0);
    // Dropping a name can leave a command word unresolved, so check again.
    loop {
        let known = bindings.len();
        let check = check_statements(tokens, lexed, &bindings, &words);
        opaque |= check.opaque;
        assigning |= check.assigning;
        plain &= !check.assigns;
        bindings.retain(|name, _| !check.assigned.iter().any(|spelled| spelled.assigns(name)));
        loops.retain(|binding| !check.assigned.iter().any(|spelled| !spelled.is_loop && spelled.assigns(&binding.name)));
        if bindings.len() == known || opaque || assigning {
            break;
        }
    }
    let proven = !opaque && !assigning;
    let programs = leading.unwrap_or_else(|| bindings.keys().cloned().collect()).into_iter()
        .filter(|name| bindings.contains_key(name) && definitions(script, name) <= 1)
        .collect();
    ScriptBindings {
        programs: (proven && plain).then_some(programs),
        bindings: proven.then_some(bindings),
        loops: if proven { loops } else { Vec::new() },
        stable: !opaque,
        background,
    }
}

/// Every `for NAME in WORD...` whose words are literal, plain and unsplit, with
/// the body in which `NAME` holds one of them.
fn literal_loops<'a>(tokens: &[ShellToken], lexed: &ShellLexed, raw: &dyn Fn(usize) -> &'a str) -> Vec<LoopBinding> {
    let word = |at: usize| match tokens.get(at) {
        Some(ShellToken::Word(word)) => Some(word.as_str()),
        _ => None,
    };
    let headers: Vec<(usize, &str)> = (0..tokens.len())
        .filter(|&at| matches!(word(at), Some("for" | "select")))
        .filter_map(|at| Some((at, word(at + 1)?)))
        .collect();
    let functions = tokens.iter().any(|token| matches!(token, ShellToken::Word(word) if word == "function"))
        || tokens.windows(2).any(|pair| pair == [ShellToken::Operator('('), ShellToken::Operator(')')]);
    let after_operator = |at: usize| at == 0 || matches!(tokens[at - 1], ShellToken::Operator(_));
    headers.iter().filter_map(|&(at, name)| {
        let starts_command = after_operator(at) || word(at - 1).is_some_and(|before| before == "{" || is_block_keyword(before));
        if raw(at) != "for" || !starts_command || raw(at + 1) != name || word(at + 2) != Some("in")
            || !is_shell_variable_name(name) || PROTECTED_NAMES.contains(&name) || matches!(name, "REPLY" | "MAPFILE")
        {
            return None;
        }
        let end = (at + 3..tokens.len()).find(|&index| matches!(tokens[index], ShellToken::Operator(_)))?;
        let values = (at + 3..end).map(|index| {
            word(index).filter(|value| lexed.literals[index] && !value.is_empty() && !value.starts_with(['-', '~'])
                && value.chars().all(safe_character)).map(String::from)
        }).collect::<Option<Vec<_>>>().filter(|values| !values.is_empty())?;
        let open = (end..tokens.len()).find(|&index| tokens[index] != ShellToken::Operator(';'))?;
        if tokens[end] != ShellToken::Operator(';') || raw(open) != "do" {
            return None;
        }
        let mut depth = 0;
        let close = (open..tokens.len()).find(|&index| {
            if after_operator(index) || word(index - 1).is_some_and(is_block_keyword) {
                match raw(index) {
                    "do" => depth += 1,
                    "done" => depth -= 1,
                    _ => {}
                }
            }
            depth == 0
        })?;
        let reused = headers.iter().any(|&(other, spelled)| other != at && spelled == name
            && (functions || (open..close).contains(&other)));
        (!reused).then(|| LoopBinding { name: name.to_string(), values, counter: false, body: open..close })
    }).collect()
}

/// A builtin's spelled argument that may name a variable it assigns.
struct AssignedArgument {
    text: String,
    /// `export NAME=value` spells its name exactly; other forms may bury it.
    exact: bool,
    is_loop: bool,
}

impl AssignedArgument {
    fn assigns(&self, name: &str) -> bool {
        if self.exact { self.text == name } else { self.text.contains(name) }
    }
}

#[derive(Default)]
struct StatementCheck {
    opaque: bool,
    /// Any bound name may change.
    assigning: bool,
    /// Some builtin assigns a name.
    assigns: bool,
    assigned: Vec<AssignedArgument>,
}

fn check_statements<'a>(
    tokens: &[ShellToken],
    lexed: &ShellLexed,
    bindings: &Bindings,
    words: &dyn Fn(std::ops::Range<usize>) -> Vec<(usize, &'a str)>,
) -> StatementCheck {
    let mut check = StatementCheck::default();
    let mut start = 0;
    for end in 0..=tokens.len() {
        // The `&` of `>&file` and the `|` of `>|file` belong to the redirect.
        if end < tokens.len() && (!matches!(tokens[end], ShellToken::Operator(';' | '&' | '|' | '(' | ')'))
            || (end > 0 && matches!(tokens[end], ShellToken::Operator('&' | '|'))
                && matches!(tokens[end - 1], ShellToken::Operator('<' | '>'))))
        {
            continue;
        }
        let redirects = redirect_words(&tokens[start..end]);
        let spelled: Vec<(usize, &str)> = words(start..end).into_iter()
            .filter(|(index, _)| !redirects[index - start])
            .collect();
        // (word, literal after binding, spelled with an expansion)
        let argv: Vec<(String, bool, bool)> = spelled.iter()
            .map(|&(index, word)| match lexed.literals[index] {
                true => (word.to_string(), true, false),
                false => match substitute(word, &token_references(&lexed.references, &lexed.ends, index), bindings, false) {
                    Some(resolved) => {
                        let literal = !resolved.contains(['*', '?', '[']);
                        (resolved, literal, true)
                    }
                    None => (word.to_string(), false, true),
                },
            })
            .collect();
        start = end + 1;
        let names: Vec<String> = argv.iter().map(|(word, ..)| word.clone()).collect();
        let at = unwrapped_command_index(&names);
        if names[..at.unwrap_or(names.len())].iter().any(|word| word == "coproc") {
            check.opaque = true;
        }
        let Some(at) = at else { continue };
        let (command, literal, dynamic) = &argv[at];
        // `[` and `[[` spelled as the command word are the test commands, not
        // a glob. Any other command word from an expansion runs as a path,
        // never a builtin.
        let test = matches!(spelled[at].1, "[" | "[[");
        if *dynamic && !test && !(*literal && command.contains('/')) {
            check.opaque = true;
            continue;
        }
        let args = &argv[at + 1..];
        let command = command.as_str();
        if OPAQUE_BUILTINS.contains(&command) {
            check.opaque = true;
        } else if matches!(command, "printf" | "wait") {
            // Options, including the name `-v` or `-p` takes, come before the
            // first operand (printf's format); no later word is an option.
            let option = if command == "printf" { 'v' } else { 'p' };
            for (arg, literal, _) in args {
                if !literal {
                    check.opaque = true;
                    break;
                }
                if arg == "--" || arg == "-" || !arg.starts_with('-') {
                    break;
                }
                check.assigning |= arg.contains(option);
            }
        } else if ASSIGNING_BUILTINS.contains(&command) {
            check.assigns = true;
            // The names it assigns must be spelled, so a mention finds them.
            check.opaque |= !match command {
                "for" | "select" => args.first().is_some_and(|(arg, literal, _)| *literal && is_shell_variable_name(arg)),
                "declare" | "typeset" | "local" | "export" | "readonly" => args.iter().all(|(arg, literal, _)| {
                    *literal || arg.split_once('=').is_some_and(|(name, _)| is_shell_variable_name(name))
                }),
                _ => args.iter().all(|(_, literal, _)| *literal),
            };
            // `declare` and its kin set attributes and namerefs, `let` runs
            // arithmetic and an exported function redefines a child's
            // commands. An array subscript runs arithmetic too.
            check.assigning |= matches!(command, "declare" | "typeset" | "local" | "readonly" | "let")
                || (command == "export" && args.iter().any(|(arg, ..)| arg.starts_with('-') && arg.contains('f')))
                || tokens.iter().any(|token| matches!(token, ShellToken::Word(word)
                    if word.split_once('[').is_some_and(|(name, rest)| is_shell_variable_name(name)
                        && (rest.contains("]=") || rest.contains("]+=") || rest.ends_with(']')))));
            let operands = if matches!(command, "for" | "select") { &args[..args.len().min(1)] } else { args };
            for (arg, ..) in operands {
                // `export NAME` leaves the value alone.
                let Some(text) = (match command {
                    "export" => arg.split_once('=').map(|(name, _)| name.trim_end_matches('+')),
                    _ => Some(arg.as_str()),
                }) else { continue };
                check.assigning |= PROTECTED_NAMES.contains(&text);
                check.assigned.push(AssignedArgument {
                    text: text.to_string(),
                    exact: matches!(command, "export" | "for"),
                    is_loop: command == "for",
                });
            }
        }
    }
    check
}

pub(super) fn array_elements(tokens: &[ShellToken]) -> Vec<String> {
    let mut depth = 0;
    let mut elements = Vec::new();
    for token in tokens {
        match token {
            ShellToken::Operator('(') => depth += 1,
            ShellToken::Operator(')') if depth == 0 => break,
            ShellToken::Operator(')') => depth -= 1,
            ShellToken::Word(word) if depth == 0 => elements.push(word.clone()),
            _ => {}
        }
    }
    if elements.is_empty() { vec![String::new()] } else { elements }
}

fn oldpwd_values(dirs: &Directories) -> Vec<String> {
    dirs.iter()
        .map(|dir| dir.as_ref().map_or_else(|| "$OLDPWD".into(), |path| path.display().to_string()))
        .collect()
}

fn pwd_values(dirs: &Directories) -> Vec<String> {
    dirs.iter()
        .map(|dir| {
            dir.as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "$PWD".into())
        })
        .collect()
}

/// Expanded words are operands, not new shell operators; wrappers are then
/// unwrapped again and all known write commands use the existing recognizers.
fn resolve_executable(
    tokens: &mut Vec<ShellToken>,
    literals: &mut Vec<bool>,
    values: &HashMap<String, Vec<String>>,
    outer_shell: bool,
) -> Result<(), &'static str> {
    for _ in 0..16 {
        let redirects = redirect_words(tokens);
        let positions: Vec<_> = tokens
            .iter()
            .enumerate()
            .filter_map(|(position, token)| match token {
                ShellToken::Word(word) if !redirects[position] => Some((position, word.clone())),
                _ => None,
            })
            .collect();
        let words: Vec<_> = positions.iter().map(|(_, word)| word.clone()).collect();
        let Some(index) = unwrapped_command_index(&words) else {
            return Ok(());
        };
        let word = &words[index];
        if !word.contains(['$', '`', '*', '?'])
            && (!word.contains('[') || matches!(word.as_str(), "[" | "[["))
        {
            return Ok(());
        }
        let position = positions[index].0;
        let mut expanded = expand_factory_shell_word(word, values);
        if outer_shell && !literals[position] && expanded.as_slice() == [word.as_str()]
            && let Some(name) = word.strip_prefix("${").and_then(|name| name.strip_suffix('}'))
                .or_else(|| word.strip_prefix('$'))
            && is_shell_variable_name(name) && !values.contains_key(name)
            && let Ok(value) = cas_core::env_overlay::var(name)
            && !value.is_empty() && !value.contains(char::is_whitespace)
            && !value.contains(['$', '`', '*', '?', '['])
        {
            expanded = vec![value];
        }
        if expanded.len() != 1 || expanded[0] == *word {
            return Err("an unresolved shell executable");
        }
        let replacement: Vec<_> = expanded[0]
            .split_whitespace()
            .map(|word| ShellToken::Word(word.into()))
            .collect();
        literals.splice(
            position..position + 1,
            std::iter::repeat_n(true, replacement.len()),
        );
        tokens.splice(position..position + 1, replacement);
    }
    Err("an unresolved shell executable")
}

/// Where an `sh`-family invocation reads its commands.
pub(super) enum ShellSource {
    /// The `-c` command string at this argument; `$0`, `$1`, … follow it.
    Command(usize),
    Script(usize),
    Stdin,
    /// Bash refuses an option it does not know and runs nothing.
    Rejected,
}

/// The `sh`-family argv grammar: option bundles, where each `o`/`O` takes the
/// following word and `--rcfile`/`--init-file` take one, end at `--`, `-` or
/// the first operand. With `-c` that operand is the command string.
pub(super) fn shell_source(shell: &str, args: &[String]) -> Result<ShellSource, &'static str> {
    const UNRESOLVED: &str = "a shell command without a resolvable payload";
    let rejected = || if shell == "bash" { Ok(ShellSource::Rejected) } else { Err(UNRESOLVED) };
    let (mut at, mut command, mut stdin, mut short) = (0, false, false, false);
    while let Some(arg) = args.get(at) {
        if arg == "--" || arg == "-" {
            at += 1;
            break;
        }
        if let Some(long) = arg.strip_prefix("--") {
            at += match long {
                _ if short => return rejected(),
                "rcfile" | "init-file" => 2,
                "login" | "noprofile" | "norc" | "posix" | "restricted" | "verbose" | "noediting"
                | "debug" | "debugger" | "dump-strings" | "dump-po-strings" | "pretty-print" => 1,
                _ => return rejected(),
            };
            continue;
        }
        let Some(flags) = arg.strip_prefix(['-', '+']).filter(|flags| !flags.is_empty()) else { break };
        short = true;
        let mut values = 0;
        for flag in flags.chars() {
            match flag {
                'c' | 's' if arg.starts_with('+') => return rejected(),
                'c' => command = true,
                's' => stdin = true,
                'o' | 'O' => values += 1,
                _ if "abefhkmnptuvxBCEHPTilrD".contains(flag) => {}
                _ => return rejected(),
            }
        }
        at += 1 + values;
    }
    if at > args.len() {
        return Err(UNRESOLVED);
    }
    // Brace expansion can turn one word into options or another operand.
    let braced = |word: &String| word.contains('{') && (word.contains(',') || word.contains(".."));
    if args[..at].iter().any(braced) || (!command && args.get(at).is_some_and(braced)) {
        return Err(UNRESOLVED);
    }
    match args.get(at) {
        Some(_) if command => Ok(ShellSource::Command(at)),
        None if command => Err(UNRESOLVED),
        Some(_) if !stdin => Ok(ShellSource::Script(at)),
        _ => Ok(ShellSource::Stdin),
    }
}

fn is_positional(name: &str) -> bool {
    matches!(name, "@" | "*") || (!name.is_empty() && name.bytes().all(|byte| byte.is_ascii_digit()))
}

/// `$0`, `$1`, … and `$@`/`$*` of a `-c` command string, from the words after
/// it. After `shift` each parameter may be any argument. Functions take their
/// own parameters and `set` operands replace them, so either leaves all unknown.
fn positional_values(payload: &str, arguments: &[Vec<String>]) -> HashMap<String, Vec<String>> {
    let tokens = factory_shell_tokens(&shell_command_without_heredoc_bodies(payload));
    if tokens.windows(2).any(|pair| pair == [ShellToken::Operator('('), ShellToken::Operator(')')])
        || tokens.iter().any(|token| matches!(token, ShellToken::Word(word) if word == "function"))
    {
        return HashMap::new();
    }
    let mut shifts = false;
    for words in shell_statement_words(payload) {
        let Some(index) = unwrapped_command_index(&words) else { continue };
        match shell_word_basename(&words[index]) {
            "shift" => shifts = true,
            "set" => {
                let mut rest = words[index + 1..].iter();
                while let Some(word) = rest.next() {
                    if word == "--" || !word.starts_with(['-', '+']) {
                        return HashMap::new();
                    }
                    for _ in word.matches('o') {
                        rest.next();
                    }
                }
            }
            _ => {}
        }
    }
    let mut values = HashMap::new();
    let Some((name, parameters)) = arguments.split_first() else { return values };
    values.insert("0".into(), name.clone());
    let every = if parameters.is_empty() { vec![String::new()] } else { parameters.concat() };
    for index in 1..=9 {
        let value = match shifts {
            true => every.clone(),
            false => parameters.get(index - 1).cloned().unwrap_or_else(|| vec![String::new()]),
        };
        values.insert(index.to_string(), value);
    }
    values.insert("@".into(), every.clone());
    values.insert("*".into(), every);
    values
}

/// The line-based extractor cannot prove Bash boundaries for these forms.
/// Refuse them before projection can hide executable text as heredoc data.
fn check_heredoc_boundaries(script: &str) -> Result<(), &'static str> {
    let joined = script.replace("\\\n", "");
    let projected = shell_command_without_heredoc_bodies(&joined);
    let delimiters = heredoc_delimiters(&projected);
    if !delimiters.is_empty()
        && script.chars().any(|ch| ch.is_whitespace() && !matches!(ch, ' ' | '\t' | '\n'))
    {
        return Err("an unresolved shell payload");
    }
    // ANSI-C quoting needs escape decoding and locale quoting can translate
    // the delimiter. Removing a leading dollar alone cannot prove either.
    if !delimiters.is_empty() && projected.split("<<").skip(1).any(|tail| {
        let tail = tail.strip_prefix('-').unwrap_or(tail).trim_start_matches([' ', '\t']);
        // Stop at an unquoted word boundary, preserving quoted blanks and
        // fragments such as E$"O"F in the same raw delimiter word.
        let mut quote = None;
        let mut escaped = false;
        let end = tail.char_indices().find_map(|(index, ch)| {
            if escaped {
                escaped = false;
            } else if ch == '\\' && quote != Some('\'') {
                escaped = true;
            } else if quote == Some(ch) {
                quote = None;
            } else if quote.is_none() {
                if matches!(ch, '\'' | '"') {
                    quote = Some(ch);
                } else if ch.is_whitespace() || matches!(ch, ';' | '|' | '&' | '<' | '>' | '(' | ')') {
                    return Some(index);
                }
            }
            None
        }).unwrap_or(tail.len());
        tail[..end].contains("$'") || tail[..end].contains("$\"")
    }) {
        return Err("an unresolved shell payload");
    }
    let mut logical_line = String::new();
    let mut continued = false;
    for line in script.split_inclusive('\n') {
        if let Some(prefix) = line.strip_suffix("\\\n") {
            logical_line.push_str(prefix);
            continued = true;
            continue;
        }
        logical_line.push_str(line);
        if continued && !heredoc_delimiters(&logical_line).is_empty() {
            return Err("an unresolved shell payload");
        }
        logical_line.clear();
        continued = false;
    }
    Ok(())
}

fn collect_script(
    script: &str,
    mut dirs: Directories,
    original: &Path,
    inherited: &HashMap<String, Vec<String>>,
    inherited_exports: &HashSet<String>,
    depth: usize,
    trust: Trust<'_>,
    effects: &mut ShellEffects,
) -> Result<Directories, &'static str> {
    if depth > 8 {
        return Err("a shell payload beyond the resolution limit");
    }
    check_heredoc_boundaries(script)?;
    let projected = shell_command_without_heredoc_bodies(script);
    let mut lexed = factory_shell_lex(&projected, ShellProjection::FilesystemEffects, 0);
    if lexed.unresolved_at.is_some() {
        return Err("an unresolved shell payload");
    }
    conditional_arithmetic(&projected, &lexed)?;
    for &(start, end) in &lexed.parameters {
        parameter_arithmetic(&projected[start..end])?;
    }
    arithmetic_commands(&projected, &mut lexed)?;
    let case_tokens = case_syntax(&projected, &lexed)?;
    // Credential reads keep their over-approximating values below; write,
    // link, executable and directory decisions use only literal bindings.
    let read_mode = effects.read_contexts.is_some();
    let mentions = mentioned_names(script);
    // Only the outermost script knows its environment and initial cwd.
    let mut proof = literal_bindings(script, &projected, &lexed,
        std::env::var("HOME").ok().filter(|_| depth == 0),
        match dirs.as_slice() {
            [Some(cwd)] if depth == 0 => cwd.to_str().map(String::from),
            _ => None,
        });
    let loops = std::mem::take(&mut proof.loops);
    if read_mode {
        proof = ScriptBindings { bindings: None, programs: None, loops: Vec::new(), stable: true, background: false };
    }
    let bindings_known = !read_mode && trust.bindings && proof.bindings.is_some();
    let proof_background = proof.background;
    let stable = read_mode || (trust.directories && proof.stable);
    // A directory variable keeps the directory model's value only while it is
    // proven unchanged: the script never names it and nothing could rename it.
    let unmodified = |name: &str| read_mode || (stable && !mentions.contains(name));
    // A prefix value holds while nothing in this script can redefine its name.
    let prefix = trust.prefix.filter(|_| proof.bindings.is_some());
    let programs_known = trust.programs && proof.programs.is_some();
    let mut programs = proof.programs.filter(|_| bindings_known && trust.programs).unwrap_or_default();
    if programs_known {
        programs.extend(prefix.into_iter().flatten().map(|(name, _)| name.clone()));
    }
    let mut bindings = proof.bindings.filter(|_| bindings_known).unwrap_or_default();
    bindings.extend(prefix.into_iter().flatten()
        .filter(|(name, _)| definitions(script, name) == 0)
        .map(|(name, value)| (name.clone(), value.clone())));
    // The secret-file guard does not read variables inside a child shell, so
    // there only the names that may spell a program bind.
    if depth > 0 {
        bindings.retain(|name, _| programs.contains(name));
    }
    // A child or substitution binds only under a script without background jobs.
    let nested_trust = Trust {
        bindings: bindings_known && programs_known && !proof_background,
        programs: programs_known,
        directories: stable,
        prefix: None,
    };
    // The outer environment still names an executable the script never mentions.
    let unbound: HashMap<String, Vec<String>> = mentions.iter()
        .filter(|name| is_shell_variable_name(name))
        .map(|name| (name.to_string(), vec![format!("${name}")]))
        .collect();
    let references = std::mem::take(&mut lexed.references);
    let (tokens, literal_words, source_ends) = (lexed.tokens, lexed.literals, lexed.ends);
    let captured_status: HashSet<String> = tokens
        .iter()
        .filter_map(|token| match token {
            ShellToken::Word(word) => {
                let (name, value) = word.split_once('=')?;
                (value == "$?" && is_shell_variable_name(name)).then(|| name.to_string())
            }
            _ => None,
        })
        .collect();
    let numeric = numeric_names(&tokens, &loops);
    let named: HashSet<String> = script.split(|ch: char| ch != '_' && !ch.is_ascii_alphanumeric())
        .filter(|name| is_shell_variable_name(name)).map(String::from).collect();
    effects.subscript_payload |= tokens.iter().any(|token| matches!(token, ShellToken::Word(word)
        if word.split_once('[').is_some_and(|(_, rest)| rest.contains("$(") || rest.contains('`'))));
    // Credential reads use bindings visible before each statement.
    let mut directory_values = inherited.clone();
    for name in ENVIRONMENT_DIRECTORIES {
        if let Ok(value) = std::env::var(name) {
            directory_values
                .entry(name.into())
                .or_insert_with(|| vec![value]);
        }
    }
    directory_values.insert("PWD".into(), pwd_values(&dirs));
    let mut exported = inherited_exports.clone();
    let mut export_scopes = Vec::new();
    let conditional_bindings = tokens.iter().any(|token| matches!(token,
        ShellToken::Word(word) if matches!(word.as_str(), "if" | "while" | "until" | "for" | "case")));
    let mut alternatives = Vec::new();
    // Rendering quotes every word, including originally unquoted delimiters.
    // Keep the source's expansion provenance paired with the shared extractor.
    let mut heredocs = shell_heredocs(script).into_iter();
    if heredocs.as_slice().iter().any(|body| !body.terminated) {
        return Err("an unresolved shell payload");
    }
    let mut scopes = Vec::new();
    let mut directory_stack = Vec::new();
    // Credential reads only. A function or coprocess body runs later or never,
    // and a piped or background compound command runs in a subshell. Their
    // extents are not modelled, so each directory change is only possible.
    let deferred_bodies = read_mode
        && (tokens.windows(2).any(|pair| pair == [ShellToken::Operator('('), ShellToken::Operator(')')])
            || tokens.iter().any(|token| matches!(token,
                ShellToken::Word(word) if matches!(word.as_str(), "function" | "coproc"))));
    effects.deferred_bodies |= deferred_bodies;
    let compound = read_mode && tokens.iter().any(|token| matches!(token, ShellToken::Word(word)
        if matches!(word.as_str(), "{" | "if" | "while" | "until" | "for" | "select" | "case")));
    let has_lone = |operator| (0..tokens.len())
        .any(|at| lone_operator(&tokens, &projected, &source_ends, at) == Some(operator));
    let background_compound = compound && has_lone('&');
    let piped_compound = compound && has_lone('|');
    // Directories and stack on entry to the current and-or list, which a
    // trailing background `&` runs in a subshell.
    // `cd -` and `$OLDPWD` name the previous directory; unknown before the
    // first change unless the enclosing shell bound it.
    let mut previous_dirs: Directories = inherited.get("OLDPWD").map_or_else(|| vec![None], |known| {
        known.iter().map(|path| (!path.contains('$')).then(|| PathBuf::from(path))).collect()
    });
    directory_values.insert("OLDPWD".into(), oldpwd_values(&previous_dirs));
    let mut previous_alternatives: Directories = Vec::new();
    let mut list_entry = (dirs.clone(), directory_stack.clone(), previous_dirs.clone());
    // The directories on entry to each open `case`. Only one arm runs, so no arm
    // sees a `cd` from an earlier one and any of them may be the one that ran.
    let mut case_entries: Vec<Directories> = Vec::new();
    let mut continuation = false;
    // Credential reads: the reader and operands before an unquoted argument
    // substitution, which the words after it continue.
    let mut continuation_head = String::new();
    let mut start: usize = 0;
    for end in 0..=tokens.len() {
        let syntax = case_tokens.get(end).copied().unwrap_or(CaseSyntax::Code);
        let separator = match (syntax, tokens.get(end)) {
            (CaseSyntax::Esac, _) => {
                for directory in case_entries.pop().unwrap_or_default() {
                    add_directory(&mut dirs, directory);
                }
                continue;
            }
            (CaseSyntax::Hidden, _) => continue,
            (CaseSyntax::FirstArm | CaseSyntax::NextArm, _) => Some(';'),
            // The `&` of `>&file` and the `|` of `>|file` belong to the redirect.
            (CaseSyntax::Code, Some(ShellToken::Operator('&' | '|')))
                if end > 0 && matches!(tokens[end - 1], ShellToken::Operator('<' | '>')) =>
            {
                continue;
            }
            (CaseSyntax::Code, Some(ShellToken::Operator(ch @ (';' | '&' | '|' | '(' | ')')))) => Some(*ch),
            (CaseSyntax::Code, None) => None,
            (CaseSyntax::Code, _) => continue,
        };
        // Credential reads: only a conditional block still open before a
        // statement can skip it, including a `{ }` group after `&&` or `||`.
        // A closer counts only when spelled unquoted in command position.
        let before = &tokens[..start.min(tokens.len())];
        let mut open_blocks: Vec<bool> = Vec::new();
        for (at, token) in before.iter().enumerate() {
            if case_tokens[at] == CaseSyntax::Esac {
                open_blocks.pop();
                continue;
            }
            let ShellToken::Word(word) = token else { continue };
            let closer = case_tokens[at] == CaseSyntax::Code
                && at > 0
                && matches!(before[at - 1], ShellToken::Operator(';' | '&'))
                && projected.get(source_ends[at - 1]..source_ends[at]).is_some_and(|source| source.trim_start() == word);
            match word.as_str() {
                "if" | "while" | "until" | "for" | "select" | "case" => open_blocks.push(true),
                "{" => open_blocks.push(at > 0 && matches!(before[at - 1], ShellToken::Operator('&' | '|'))),
                "fi" | "done" | "}" if closer => {
                    open_blocks.pop();
                }
                _ => {}
            }
        }
        let conditional_before = open_blocks.contains(&true);
        let after_operator = matches!(tokens.get(start.wrapping_sub(1)), Some(ShellToken::Operator('&' | '|')));
        let assignment_may_skip = if read_mode { conditional_before } else { conditional_bindings } || after_operator;
        let numeric_may_skip = conditional_before || after_operator;
        // Pattern text and `esac` are not operands of anything.
        let visible: Vec<usize> =
            (start..end).filter(|index| case_tokens[*index] == CaseSyntax::Code).collect();
        let visible_tokens: Vec<ShellToken> = visible.iter().map(|&index| tokens[index].clone()).collect();
        // Preserve original argv spelling (notably numeric redirect fds).
        // The context is paired here with its source span, never by argv match.
        let source_start = start.checked_sub(1).map_or(0, |index| source_ends[index]);
        let source_end = source_ends.get(end).map_or(projected.len(), |end| end - 1);
        let mut read_command = projected[source_start..source_end].to_string();
        let mut statement = visible_tokens.as_slice();
        let mut skipped_keywords = 0;
        // Only a compound command can carry a piped one's directory change, so
        // a change outside every block does persist.
        let in_block = !open_blocks.is_empty()
            || matches!(statement.first(), Some(ShellToken::Word(word)) if word == "{" || is_block_keyword(word));
        let unordered_cwd = deferred_bodies || background_compound || (piped_compound && in_block);
        // After a pipe or background `&` (past newlines), a directory change
        // may not reach the next command; before a pipe it never does.
        let keep_alternatives = unordered_cwd
            || (read_mode
                && (0..start).rev().find(|&at| tokens[at] != ShellToken::Operator(';')).is_some_and(
                    |at| match &tokens[at] {
                        ShellToken::Operator('|') => true,
                        ShellToken::Operator('&') => at == 0 || tokens[at - 1] != ShellToken::Operator('&'),
                        _ => false,
                    },
                ));
        let pipe_element = read_mode && lone_operator(&tokens, &projected, &source_ends, end) == Some('|');
        start = end + 1;
        while matches!(statement.first(), Some(ShellToken::Word(word))
            if matches!(word.as_str(), "{" | "if" | "then" | "else" | "elif" | "do" | "while" | "until" | "!"))
        {
            statement = &statement[1..];
            skipped_keywords += 1;
        }
        let substitution_scope = separator == Some('(')
            && matches!(statement.last(), Some(ShellToken::Word(word)) if word.ends_with('$'));
        // `NAME=(...)` assigns an array: its words are data, not a subshell.
        let array_name = (separator == Some('(') && end > 0 && source_ends[end - 1] + 1 == source_ends[end])
            .then(|| match statement.last() {
                Some(ShellToken::Word(word)) => word.strip_suffix('=').map(|name| name.strip_suffix('+').unwrap_or(name)),
                _ => None,
            })
            .flatten()
            .filter(|name| is_shell_variable_name(name))
            .map(String::from);
        // The substitution's output stands in as one opaque operand.
        let substitution_head = substitution_scope.then(|| format!(
            "{}{}SUBSTITUTION",
            if continuation { continuation_head.as_str() } else { "" },
            read_command.strip_suffix('$').unwrap_or(&read_command),
        ));
        // A loop variable holds one of its literal words inside its own body.
        let active: Vec<&LoopBinding> = loops.iter().filter(|binding| binding.body.contains(&end)).collect();
        for binding in &loops {
            if binding.body.contains(&end) {
                directory_values.insert(binding.name.clone(), binding.values.clone());
            } else if let Some(outer) = inherited.get(&binding.name) {
                directory_values.insert(binding.name.clone(), outer.clone());
            } else {
                directory_values.remove(&binding.name);
            }
        }
        let mut incoming = dirs.clone();
        let mut incoming_previous = previous_dirs.clone();
        let and_then =
            separator == Some('&') && tokens.get(end + 1) == Some(&ShellToken::Operator('&'));
        if !statement.is_empty() {
            let mut statement = statement.to_vec();
            let mut statement_literals: Vec<bool> =
                visible[skipped_keywords..].iter().map(|&index| literal_words[index]).collect();
            // `cd` also takes the directory model's single current value of
            // an unmodified directory variable it expands.
            let changes_directory = bindings_known && !proof_background && !continuation && {
                let words = command_words(&statement);
                unwrapped_command_index(&words).is_some_and(|at| matches!(shell_word_basename(&words[at]), "cd" | "pushd"))
            };
            let mut directory_bindings = HashMap::new();
            if changes_directory {
                directory_bindings = bindings.clone();
                for name in environment_names() {
                    if unmodified(&name) && !directory_bindings.contains_key(&name)
                        && let Some([value]) = directory_values.get(&name).map(Vec::as_slice)
                        && !value.contains(['$', '`'])
                    {
                        directory_bindings.insert(name, (value.clone(), 0));
                    }
                }
            }
            let statement_bindings = if changes_directory { &directory_bindings } else { &bindings };
            let resolve = |values: &Bindings| -> Result<_, &'static str> {
                let (mut statement, mut literals) = (statement.clone(), statement_literals.clone());
                let mut fill = |statement: &mut [ShellToken], literals: &mut [bool], admit: &dyn Fn(usize, &[&ShellReference], &str) -> bool| {
                    for (offset, &index) in visible[skipped_keywords..].iter().enumerate() {
                        let used = token_references(&references, &source_ends, index);
                        if let ShellToken::Word(word) = &statement[offset]
                            && let Some(resolved) = substitute(word, &used, values, false)
                            && admit(offset, &used, &resolved)
                        {
                            literals[offset] = !resolved.contains(['*', '?', '[']);
                            statement[offset] = ShellToken::Word(resolved);
                        }
                    }
                };
                if continuation || read_mode {
                    fill(&mut statement, &mut literals, &|_, _, _| true);
                    if read_mode && !continuation {
                        resolve_executable(&mut statement, &mut literals, &directory_values, depth == 0)?;
                    }
                    return Ok((statement, literals));
                }
                // The program and the words before it first, from the names
                // that may spell one or as a path whose last part is spelled.
                let spelled = statement.clone();
                fill(&mut statement, &mut literals, &|offset, used, resolved| {
                    used.iter().all(|reference| programs.contains(&reference.name))
                        || (!resolved.contains('=') && matches!(&spelled[offset], ShellToken::Word(word)
                            if word.rsplit_once('/').is_some_and(|(_, last)| !last.is_empty() && !last.contains('$'))))
                });
                let before = statement.len();
                resolve_executable(&mut statement, &mut literals, &unbound, depth == 0)?;
                if statement.len() != before {
                    return Ok((statement, literals));
                }
                // Then the operands. A shell's payload stays as spelled.
                let redirects = redirect_words(&statement);
                let positions: Vec<usize> = (0..statement.len())
                    .filter(|&at| matches!(statement[at], ShellToken::Word(_)) && !redirects[at])
                    .collect();
                let words = command_words(&statement);
                let program = unwrapped_command_index(&words);
                let runs_text = program.is_some_and(|at| matches!(shell_word_basename(&words[at]),
                    "sh" | "bash" | "dash" | "zsh" | "ksh" | "script" | "su" | "runuser" | "eval"))
                    || env_split_string_payload(&words).is_some();
                let resolved = statement.clone();
                fill(&mut statement, &mut literals, &|offset, _, _| {
                    redirects[offset]
                        || matches!(&resolved[offset], ShellToken::Word(word)
                            if word.split_once('=').is_some_and(|(name, _)| is_shell_variable_name(name)))
                        || (!runs_text && program.is_some_and(|at| offset > positions[at]))
                });
                Ok((statement, literals))
            };
            // Paths naming loop variables are judged once per value.
            let mut passes: Vec<Bindings> = Vec::new();
            if bindings_known && depth == 0 {
                for binding in &active {
                    if !visible[skipped_keywords..].iter().any(|&index| token_references(&references, &source_ends, index)
                        .iter().any(|reference| reference.name == binding.name))
                    {
                        continue;
                    }
                    if binding.counter || passes.len().max(1) * binding.values.len() > 64 {
                        continue;
                    }
                    if passes.is_empty() {
                        passes.push(statement_bindings.clone());
                    }
                    passes = passes.iter().flat_map(|pass| binding.values.iter().map(|value| {
                        let mut pass = pass.clone();
                        pass.insert(binding.name.clone(), (value.clone(), 0));
                        pass
                    })).collect();
                }
            }
            let mut iterations = passes.iter().map(|pass| Ok(resolve(pass)?.0)).collect::<Result<Vec<_>, &'static str>>()?;
            let (resolved, literals) = resolve(statement_bindings)?;
            (statement, statement_literals) = (resolved, literals);
            let mut command = render(&statement);
            let rendered = command.len();
            if iterations.is_empty() {
                iterations.push(statement.clone());
            }
            if continuation {
                // Words after an argument substitution continue the original
                // command. Redirections still count, but arguments are never
                // reclassified as executables or filesystem commands.
                command = format!("true {command}");
            }
            let command_start = command.len() - rendered;
            // The existing script-write recognizer needs the body attached to
            // its receiving command, rather than interpreted as shell words.
            let mut expanding_bodies = Vec::new();
            for expected in heredoc_delimiters(&command) {
                let ShellHeredoc { delimiter, text: body, .. } =
                    heredocs.next().ok_or("an unresolved shell payload")?;
                if expected.value != delimiter.value || expected.strip_leading_tabs != delimiter.strip_leading_tabs {
                    return Err("an unresolved shell payload");
                }
                read_command.push('\n');
                read_command.push_str(body);
                read_command.push_str(&delimiter.value);
                read_command.push('\n');
                command.push('\n');
                command.push_str(body);
                command.push_str(&delimiter.value);
                command.push('\n');
                if !delimiter.literal_body {
                    expanding_bodies.extend(heredoc_substitution_bodies(body, &delimiter)?);
                }
            }
            let redirects = redirect_words(&statement);
            let words = command_words(&statement);
            let word_literals: Vec<bool> = statement
                .iter()
                .enumerate()
                .filter_map(|(index, token)| {
                    (matches!(token, ShellToken::Word(_)) && !redirects[index])
                        .then_some(statement_literals[index])
                })
                .collect();
            // A redirect's filename is no operand, but its substitutions still run.
            let redirect_targets: Vec<(&str, bool)> = statement
                .iter()
                .enumerate()
                .filter_map(|(index, token)| match token {
                    ShellToken::Word(word) if redirects[index] => {
                        Some((word.as_str(), statement_literals[index]))
                    }
                    _ => None,
                })
                .collect();
            let index = if continuation {
                None
            } else {
                unwrapped_command_index(&words)
            };
            let name = index.map(|index| shell_word_basename(&words[index]));
            let args = index.map(|index| &words[index + 1..]).unwrap_or(&[]);
            if matches!(name, Some("test" | "[")) {
                let args = if name == Some("[") && args.last().is_some_and(|arg| arg == "]") {
                    &args[..args.len() - 1]
                } else { args };
                let mut at = 0;
                while at < args.len() {
                    // Binary operators consume both data operands. In
                    // particular, a string comparison's RHS may be "-eq".
                    let binary = args.get(at + 1).map(String::as_str);
                    if at + 2 < args.len()
                        && matches!(binary, Some("-eq" | "-ne" | "-lt" | "-gt" | "-le" | "-ge"))
                    {
                        numeric_test_operand(&args[at], &captured_status, (&numeric, &directory_values))?;
                        numeric_test_operand(
                            args.get(at + 2)
                                .ok_or("an unresolved conditional operand")?,
                            &captured_status,
                            (&numeric, &directory_values),
                        )?;
                        at += 3;
                    } else if matches!(binary, Some("=" | "==" | "!=" | "-nt" | "-ot" | "-ef")) {
                        at += 3;
                    } else if matches!(args[at].as_str(), "!" | "(" | ")" | "-a" | "-o") {
                        at += 1;
                    } else if args[at].len() == 2 && args[at].starts_with('-')
                        && !args[at].as_bytes()[1].is_ascii_digit()
                    {
                        at += 2; // A unary predicate consumes one data operand.
                    } else {
                        at += 1;
                    }
                }
            }
            if name == Some("let") {
                for arg in args.iter().filter(|arg| arg.as_str() != "--") {
                    numeric_arithmetic(arg)?;
                }
            }
            // Integer attributes persist into later ordinary assignments.
            // Without modeling those attributes/namerefs, even an initially
            // numeric declaration cannot establish inert future operands.
            if name == Some("integer") || (matches!(name, Some("declare" | "typeset" | "local"))
                && args.iter().any(|arg| arg.contains(['$', '`'])
                    || (arg.starts_with('-') && !arg.contains('=') && arg.contains('i'))))
            {
                return Err("an unresolved arithmetic operand");
            }
            // A cwd-changing wrapper is scoped to the invoked command. Its
            // computed directory cannot be attributed to the hook's cwd.
            let wrapper_changes_directory = words.iter().take(index.unwrap_or(0)).any(|word| {
                matches!(word.as_str(), "-C" | "--chdir" | "-D" | "--chroot" | "-R")
                    || word.starts_with("--chdir=")
                    || word.starts_with("--chroot=")
            });
            let statement_dirs = if wrapper_changes_directory {
                vec![None]
            } else {
                dirs.clone()
            };

            for body in expanding_bodies {
                collect_script(
                    &body,
                    statement_dirs.clone(),
                    original,
                    &directory_values,
                    &exported,
                    depth + 1,
                    nested_trust,
                    effects,
                )?;
            }

            // A quoted argument may execute a substitution even though the
            // outer tokenizer correctly keeps it as one word. Its filesystem
            // effects are checked in a subprocess scope; its output remains
            // unresolved when used as an executable, directory or write path.
            let every_word = words
                .iter()
                .map(String::as_str)
                .zip(word_literals.iter().copied())
                .chain(redirect_targets.iter().copied());
            let reads = !continuation && !effects.subscript_payload && reads_operands(&words);
            for (at, (word, literal)) in every_word.enumerate() {
                if !literal {
                    let known = if reads && at < words.len() { (&named, None) } else { (&numeric, Some(&directory_values)) };
                    for body in substitution_bodies(word, known)? {
                        collect_script(
                            &body,
                            statement_dirs.clone(),
                            original,
                            &directory_values,
                            &exported,
                            depth + 1,
                            nested_trust,
                            effects,
                        )?;
                    }
                }
            }

            let body = &command[command_start + rendered..];
            for statement in &iterations {
                let command = format!("{}{}{body}", if continuation { "true " } else { "" }, render(statement));
                let words = command_words(statement);
                let mut relative_redirections = Vec::new();
                for pair in statement.windows(2) {
                    if let [ShellToken::Operator('>'), ShellToken::Word(target)] = pair
                        && !Path::new(target).is_absolute() && !target.starts_with('~')
                    {
                        relative_redirections.push(target.clone());
                    }
                }
                // Directories this command only adds children to: the destination
                // of mv/cp/install, or what mkdir is asked to make.
                let sinks: Vec<&String> = match name {
                    Some("mv" | "cp" | "install") => words.last().into_iter().collect(),
                    Some("mkdir") => words.iter().collect(),
                    _ => Vec::new(),
                };
                // Targets are judged as the bindings above spell them: the
                // recognizers expand no assignment words of their own.
                for directory in &statement_dirs {
                    let base = directory.as_deref();
                    for raw in bash_write_target_words(&command) {
                        let path = rooted(&raw, base, original)?;
                        let redirection = (!Path::new(&path).is_absolute()
                            && relative_redirections.contains(&raw)).then(|| raw.clone());
                        if sinks.contains(&&raw) {
                            effects.directory_sinks.insert(path.clone());
                        }
                        effects.writes.push((path, redirection));
                    }
                    for raw in bash_in_place_edit_targets(&command) {
                        effects.edits.push(rooted(&raw, base, original)?);
                    }
                    for (raw, recursive) in bash_delete_target_words(&command) {
                        effects.deletes.push((rooted(&raw, base, original)?, recursive));
                    }
                    if matches!(name, Some("ln" | "link" | "cp")) {
                        let base =
                            base.ok_or("a link with an unresolved effective working directory")?;
                        for link in bash_link_creations(&command, base) {
                            effects.links.push((link, base.to_path_buf()));
                        }
                    }
                }
            }

            // A leading command executes before any later conditional syntax.
            let entry_directory = depth == 0 && skipped_keywords == 0
                && effects.read_contexts.as_ref().is_some_and(|contexts| contexts.iter().all(|context| context.nested));
            if let Some(contexts) = &mut effects.read_contexts {
                if dirs.is_empty() { return Err("an unresolved credential working directory"); }
                let command = if continuation { format!("{continuation_head}{read_command}") } else { read_command };
                // Only assignments the shell has already made when this
                // statement expands its words: earlier statements, export
                // operands and prefix assignments, never a later rebinding
                // or an ordinary `NAME=value` argument.
                contexts.push(ShellReadContext {
                    command,
                    directories: dirs.clone(),
                    values: directory_values.clone(),
                    nested: depth > 0,
                });
            }
            let read_stack = effects.read_contexts.is_some();
            let read_unconditional =
                read_stack && !keep_alternatives && (!assignment_may_skip || entry_directory);
            let statement_entry = (dirs.clone(), directory_stack.clone());
            if name == Some("popd") {
                if let Some(previous) = directory_stack.pop() {
                    if keep_alternatives {
                        for directory in previous {
                            add_directory(&mut dirs, directory);
                        }
                    } else {
                        dirs = previous;
                    }
                }
            }
            if matches!(name, Some("cd" | "pushd")) {
                if name == Some("pushd") { directory_stack.push(dirs.clone()); }
                // Outside credential reads, a CDPATH or HOME the script may
                // change is unknown.
                let mut cdpath = match unmodified("CDPATH") {
                    true => directory_values.get("CDPATH").cloned().unwrap_or_default(),
                    false => vec!["$CDPATH".into()],
                };
                for word in &words[..index.unwrap_or(0)] {
                    if let Some(value) = word.strip_prefix("CDPATH=") {
                        cdpath = match read_mode {
                            true => expand_factory_shell_word(value, &directory_values),
                            false => vec![value.to_string()],
                        };
                    }
                }
                let searches_directory = cdpath.iter().any(|value| !value.is_empty());
                // A quoted literal `'$D'` names a directory spelled `$D`.
                let operands: Vec<_> = args
                    .iter()
                    .zip(&word_literals[index.map_or(0, |index| index + 1)..])
                    .filter(|(arg, _)| arg.as_str() != "--" && arg.as_str() != "-L")
                    .collect();
                let targets = match operands.as_slice() {
                    [] => directory_values
                        .get("HOME")
                        .filter(|_| unmodified("HOME"))
                        .cloned()
                        .unwrap_or_else(|| vec!["$HOME".into()]),
                    [(target, literal)] if !target.starts_with('-') => match **literal || !read_mode {
                        true => vec![target.to_string()],
                        false => expand_factory_shell_word(target, &directory_values),
                    },
                    _ => vec!["$UNRESOLVED_CWD".into()],
                };
                let mut changed = Vec::new();
                for directory in &dirs {
                    for target in &targets {
                        // Credential reads only: a glob component names one
                        // unknown entry, so the directory keeps its literal
                        // ancestors. A dot-glob may match `..` and stays unresolved.
                        let masked;
                        let target = match read_mode && !target.contains(['$', '`']) {
                            true => match target.split('/').map(|part| match part.contains(['*', '?', '[']) {
                                false => Some(part),
                                true => (!part.starts_with('.')).then_some(UNKNOWN_DIRECTORY),
                            }).collect::<Option<Vec<_>>>() {
                                Some(parts) => {
                                    masked = parts.join("/");
                                    masked.as_str()
                                }
                                None => target.as_str(),
                            },
                            false => target.as_str(),
                        };
                        // An empty expansion leaves no operand: `cd` goes home.
                        let path = if target.is_empty() || target.contains(['$', '`', '*', '?', '['])
                            || (searches_directory
                                && !Path::new(target).is_absolute()
                                && !target.starts_with('~')
                                && !target.starts_with("./")
                                && !target.starts_with("../")
                                && target != "."
                                && target != "..")
                        {
                            // CDPATH changes how a bare relative operand is
                            // searched. Require an explicit ./ or absolute
                            // directory rather than assuming the hook's cwd.

                            None
                        } else if target == "~" || target.starts_with("~/") {
                            std::env::var_os("HOME")
                                .map(PathBuf::from)
                                .map(|home| home.join(target.strip_prefix("~/").unwrap_or("")))
                        } else if Path::new(target).is_absolute() {
                            Some(PathBuf::from(target))
                        } else {
                            directory.as_ref().map(|base| base.join(target))
                        };
                        // Keep both logical and physical interpretations of
                        // parent traversal through a symlink. Neither grants
                        // authority the other would refuse.
                        if let Some(path) = &path {
                            add_directory(
                                &mut changed,
                                Some(lexically_normalize_path(path.clone())),
                            );
                        }
                        add_directory(&mut changed, path);
                    }
                }
                if name == Some("cd") && matches!(operands.as_slice(), [(target, _)] if *target == "-") {
                    changed = previous_dirs.clone();
                }
                // The next && statement requires cd to have succeeded.
                // Keep failed/skipped alternatives for later ;/|| joins.
                if (and_then && !keep_alternatives) || read_unconditional {
                    dirs = changed;
                } else {
                    for directory in changed {
                        add_directory(&mut dirs, directory);
                    }
                }
            }

            // Keep the credential guard's existing destination policy for an
            // unconditional directory command, including a later ; join.
            // Conditional/skipped commands retain the shared alternatives.
            if read_unconditional && matches!(name, Some("cd" | "pushd")) {
                incoming = dirs.clone();
            }
            // A piped change never reaches this shell; one that may be
            // skipped or not persist only adds a possible previous directory.
            if !pipe_element && matches!(name, Some("cd" | "pushd" | "popd"))
                && dirs != statement_entry.0
            {
                if !((and_then && !keep_alternatives) || read_unconditional) {
                    for directory in statement_entry.0.clone() {
                        add_directory(&mut previous_dirs, directory);
                    }
                } else {
                    previous_dirs = statement_entry.0.clone();
                }
            }
            if read_unconditional && matches!(name, Some("cd" | "pushd")) {
                incoming_previous = previous_dirs.clone();
            }
            if pipe_element {
                (dirs, directory_stack) = statement_entry;
            }
            if matches!(name, Some("cd" | "pushd" | "popd")) {
                directory_values.insert("PWD".into(), pwd_values(&dirs));
                directory_values.insert("OLDPWD".into(), oldpwd_values(&previous_dirs));
            }
            let assignments = if continuation {
                &words[..0]
            } else if name == Some("export") {
                args
            } else {
                &words[..index.unwrap_or(words.len())]
            };
            if matches!(name, Some("export"))
                || (matches!(name, Some("declare" | "typeset")) && args.iter().any(|arg| arg.starts_with('-') && arg.contains('x')))
            {
                exported.extend(args.iter().filter_map(|arg| arg.split('=').next()).filter(|name| is_shell_variable_name(name)).map(String::from));
            }
            if name == Some("set") && args.iter().any(|arg| arg == "allexport" || (arg.starts_with('-') && arg.contains('a'))) {
                exported.insert("*".into());
            }
            let rebound: Vec<&str> = match name {
                Some("read" | "readarray" | "mapfile" | "unset" | "getopts") => args.iter().map(String::as_str).collect(),
                Some("printf") => args.iter().enumerate()
                    .filter_map(|(at, arg)| if arg == "-v" { args.get(at + 1).map(String::as_str) } else { arg.strip_prefix("-v") })
                    .collect(),
                _ => Vec::new(),
            };
            let substituted = substitution_scope.then(|| words.last()).flatten()
                .filter(|word| word.ends_with('$') && assignments.contains(word));
            let unknown = assignments.iter().filter_map(|word| {
                let (target, _) = word.split_once('=')?;
                target.strip_suffix('+').or_else(|| target.split_once('[').map(|(base, _)| base))
                    .or_else(|| (substituted == Some(word)).then_some(target))
            });
            for name in rebound.into_iter().chain(unknown).filter(|name| is_shell_variable_name(name)).collect::<Vec<_>>() {
                directory_values.insert(name.into(), vec![format!("${name}")]);
            }
            // Credential reads: a command-local prefix lasts for its command;
            // afterwards the parent keeps either value (as ab5442cf3b did).
            let local = read_mode && index.is_some() && name != Some("export");
            let mut restore = Vec::new();
            for word in assignments.iter().filter(|word| substituted != Some(*word)) {
                if let Some((name, value)) = word.split_once('=')
                    && is_shell_variable_name(name)
                {
                    let expanded = expand_factory_shell_word(value, &directory_values);
                    let may_skip = if numeric.contains(name) { numeric_may_skip } else { assignment_may_skip };
                    if local {
                        restore.push((name.to_string(), directory_values.get(name).cloned()));
                    }
                    bind_alternatives(&mut directory_values, name, expanded, may_skip);
                }
            }

            let mut payload_literal = true;
            // A child shell sees exported names and its own positional
            // parameters; any other name is unknown there, however it was bound.
            let mut child = None;
            let payload = if matches!(name, Some("sh" | "bash" | "dash" | "zsh" | "ksh")) {
                match shell_source(name.unwrap_or_default(), args)? {
                    ShellSource::Command(at) => {
                        payload_literal = index
                            .and_then(|index| word_literals.get(index + 1 + at))
                            .copied()
                            .unwrap_or(false);
                        let prefix: Vec<&str> = words[..index.unwrap_or(0)].iter()
                            .filter_map(|word| word.split_once('=').map(|(name, _)| name)).collect();
                        let mut values: HashMap<String, Vec<String>> = directory_values.iter()
                            .filter(|(name, _)| !is_positional(name) && (exported.contains("*")
                                || exported.contains(*name) || prefix.contains(&name.as_str())))
                            .map(|(name, value)| (name.clone(), value.clone()))
                            .collect();
                        // Arguments expand in this shell before the child sees them.
                        let arguments: Vec<Vec<String>> = args[at + 1..].iter().enumerate().map(|(offset, arg)| {
                            match index.and_then(|index| word_literals.get(index + 2 + at + offset)) {
                                Some(true) => vec![arg.clone()],
                                _ => expand_factory_shell_word(arg, &directory_values),
                            }
                        }).collect();
                        values.extend(positional_values(&args[at], &arguments));
                        let names = values.keys().cloned().collect();
                        child = Some((values, names));
                        Some(args[at].clone())
                    }
                    ShellSource::Script(_) | ShellSource::Stdin | ShellSource::Rejected => None,
                }
            } else if matches!(name, Some("script" | "su" | "runuser")) {
                args.iter()
                    .position(|arg| {
                        arg == "--command"
                            || (arg.starts_with('-') && !arg.starts_with("--") && arg.contains('c'))
                    })
                    .map(|position| {
                        payload_literal = index
                            .and_then(|index| word_literals.get(index + position + 2))
                            .copied()
                            .unwrap_or(false);
                        args.get(position + 1)
                            .cloned()
                            .ok_or("a shell command without a resolvable payload")
                    })
                    .transpose()?
            } else if name == Some("eval") {
                let skip = usize::from(args.first().is_some_and(|arg| arg == "--"));
                payload_literal = word_literals[index.unwrap() + 1 + skip..]
                    .iter()
                    .all(|literal| *literal);
                Some(args[skip..].join(" "))
            } else {
                let payload = if continuation {
                    None
                } else {
                    env_split_string_payload(&words)
                };
                if let Some(payload) = payload.as_deref().and_then(|payload| payload.strip_prefix("env ")) {
                    let candidates: Vec<bool> = words
                        .iter()
                        .zip(&word_literals)
                        .filter(|(word, _)| {
                            *word == payload
                                || word.strip_prefix("-S") == Some(payload)
                                || word.strip_prefix("--split-string=") == Some(payload)
                        })
                        .map(|(_, literal)| *literal)
                        .collect();
                    payload_literal =
                        !candidates.is_empty() && candidates.iter().all(|literal| *literal);
                }
                payload
            };
            if let Some(payload) = payload {
                if !payload_literal {
                    return Err("an unresolved shell payload");
                }
                let (child_values, child_exports) = child.as_ref().map_or((&directory_values, &exported), |(values, names)| (values, names));
                // A command-local assignment or `env` may change the child's
                // environment, so the child proves nothing of its own from it.
                let before = &words[..index.unwrap_or(words.len())];
                let clean = !before.iter()
                    .any(|word| word.contains('=') || shell_word_basename(word) == "env");
                // Plain literal assignments directly before the shell do reach
                // it. A wrapper such as sudo may drop them.
                let prefix = (nested_trust.bindings && matches!(name, Some("sh" | "bash" | "dash")))
                    .then(|| before.iter().map(|word| {
                        let (name, value) = word.split_once('=')?;
                        (is_shell_variable_name(name) && !PROTECTED_NAMES.contains(&name)
                            && !value.is_empty() && !value.starts_with('-') && value.chars().all(safe_character))
                            .then(|| (name.to_string(), (value.to_string(), 0)))
                    }).collect::<Option<Bindings>>())
                    .flatten();
                let nested = collect_script(
                    &payload,
                    statement_dirs,
                    original,
                    child_values,
                    child_exports,
                    depth + 1,
                    if clean { nested_trust } else { Trust { bindings: false, directories: false, prefix: prefix.as_ref(), ..nested_trust } },
                    effects,
                )?;
                if name == Some("eval") {
                    for directory in nested {
                        add_directory(&mut dirs, directory);
                    }
                }
            }
            for (name, prior) in restore {
                let local_values = directory_values.remove(&name).unwrap_or_default();
                if let Some(prior) = prior {
                    directory_values.insert(name.clone(), prior);
                }
                bind_alternatives(&mut directory_values, &name, local_values, true);
            }
        }
        match syntax {
            CaseSyntax::FirstArm => case_entries.push(dirs.clone()),
            CaseSyntax::NextArm => {
                for directory in case_entries.last().cloned().unwrap_or_default() {
                    add_directory(&mut dirs, directory);
                }
            }
            _ => {}
        }
        match separator {
            Some('(') => {
                if scopes.len() >= 8 {
                    return Err("a shell payload beyond the resolution limit");
                }
                if let Some(name) = &array_name {
                    let elements = array_elements(&tokens[end + 1..]).iter()
                        .flat_map(|element| expand_factory_shell_word(element, &directory_values))
                        .collect();
                    bind_alternatives(&mut directory_values, name, elements, assignment_may_skip);
                }
                export_scopes.push(exported.clone());
                scopes.push((
                    dirs.clone(),
                    alternatives.clone(),
                    directory_values.clone(),
                    substitution_scope,
                    directory_stack.clone(),
                    list_entry.clone(),
                    (previous_dirs.clone(), previous_alternatives.clone()),
                    (std::mem::take(&mut continuation_head), substitution_head.unwrap_or_default()),
                ));
                continuation = array_name.is_some();
                if continuation {
                    continuation_head = "true ".into();
                }
            }
            Some(')') => {
                let parent = scopes.pop().ok_or("an unmatched shell scope")?;
                exported = export_scopes.pop().unwrap_or_default();
                dirs = parent.0;
                alternatives = parent.1;
                directory_values = parent.2;
                continuation = parent.3;
                directory_stack = parent.4;
                list_entry = parent.5;
                (previous_dirs, previous_alternatives) = parent.6;
                // A substitution's following words continue its command.
                let (outer, after) = parent.7;
                continuation_head = if continuation { after } else { outer };
            }
            Some('&') if and_then => {
                continuation = false;
                for directory in incoming {
                    add_directory(&mut alternatives, directory);
                }
                for directory in incoming_previous {
                    add_directory(&mut previous_alternatives, directory);
                }
            }
            Some(';') | Some('|') | None => {
                continuation = false;
                for directory in std::mem::take(&mut alternatives) {
                    add_directory(&mut dirs, directory);
                }
                for directory in std::mem::take(&mut previous_alternatives) {
                    add_directory(&mut previous_dirs, directory);
                }
                directory_values.insert("OLDPWD".into(), oldpwd_values(&previous_dirs));
            }
            Some('&') if tokens.get(end.wrapping_sub(1)) != Some(&ShellToken::Operator('&')) => {
                continuation = false;
                if read_mode && !unordered_cwd && lone_operator(&tokens, &projected, &source_ends, end).is_some() {
                    alternatives.clear();
                    previous_alternatives.clear();
                    (dirs, directory_stack, previous_dirs) = list_entry.clone();
                }
                for directory in std::mem::take(&mut alternatives) {
                    add_directory(&mut dirs, directory);
                }
                for directory in std::mem::take(&mut previous_alternatives) {
                    add_directory(&mut previous_dirs, directory);
                }
                directory_values.insert("OLDPWD".into(), oldpwd_values(&previous_dirs));
            }
            _ => {}
        }
        if matches!(separator, None | Some(';' | '('))
            || lone_operator(&tokens, &projected, &source_ends, end) == Some('&')
        {
            list_entry = (dirs.clone(), directory_stack.clone(), previous_dirs.clone());
        }
    }
    // Even a quoted body left unclaimed proves that projection/splitting
    // disagreed about shell syntax; it may have hidden subsequent commands.
    if heredocs.next().is_some() {
        return Err("an unresolved shell payload");
    }
    if !scopes.is_empty() {
        return Err("an unmatched shell scope");
    }
    Ok(dirs)
}
