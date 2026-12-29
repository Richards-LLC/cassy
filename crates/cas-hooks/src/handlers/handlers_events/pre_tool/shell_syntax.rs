//! Shell and embedded-script syntax used by the pre-tool guards: tokens, statements,
//! command words, variables, heredocs, invocations and substitutions.

use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ShellToken {
    Word(String),
    Operator(char),
}

pub(super) fn worker_command_pattern_kill(command: &str) -> bool {
    worker_command_pattern_kill_at_depth(command, 0)
}

/// Judge process searches and signal consumers over the whole shell command:
/// loops, substitutions and pipelines can carry PIDs across statement boundaries.
/// This is conservative composition, not general shell dataflow: a diagnostic
/// `pgrep ...; kill 123` still has no dynamic or piped signal operand.
pub(super) fn worker_command_pattern_kill_at_depth(command: &str, depth: usize) -> bool {
    let command = shell_command_without_heredoc_bodies(command);
    let tokens = factory_shell_tokens(&command);
    let variables = factory_shell_variable_values(&tokens);
    let statements = shell_statement_words(&command);
    let piped = tokens.contains(&ShellToken::Operator('|'));
    let mut searches = false;
    let mut process_list = false;
    let mut filters = false;
    let mut dynamic_signal = false;

    for words in &statements {
        if depth < 4
            && let Some(script) = env_split_string_payload(words)
            && worker_command_pattern_kill_at_depth(&script, depth + 1)
        {
            return true;
        }
        // The invocation scanner unwraps xargs, so retain that input edge here.
        if let Some(index) = unwrapped_command_index(words)
            && words[..index].iter().any(|word| shell_word_basename(word) == "xargs")
            && expand_factory_shell_word(&words[index], &variables).iter()
                .any(|name| shell_word_basename(name) == "kill")
        {
            dynamic_signal = true;
        }
    }

    // The shared scanner sees executable substitutions, loop bodies, eval and
    // shell payloads, while leaving echoed/quoted documentation as arguments.
    for (name, args) in shell_invocations(&command) {
        for resolved in expand_factory_shell_word(&name, &variables) {
            match shell_word_basename(&resolved) {
                "pkill" | "killall" => return true,
                "pgrep" => searches = true,
                "ps" => process_list = true,
                "grep" | "egrep" | "fgrep" | "awk" => filters = true,
                "kill" => {
                    dynamic_signal |= args.iter().any(|arg| arg.contains(['$', '`']))
                        || (piped && args.iter().all(|arg| arg.starts_with('-')));
                }
                "eval" if depth < 4 => {
                    if worker_command_pattern_kill_at_depth(&args.join(" "), depth + 1) {
                        return true;
                    }
                }
                "sh" | "bash" | "dash" | "zsh" | "ksh" if depth < 4 => {
                    if let Some(flag) = args.iter().position(|arg| {
                        arg == "--command"
                            || (arg.starts_with('-') && !arg.starts_with("--") && arg.contains('c'))
                    })
                        && let Some(script) = args.get(flag + 1)
                        && worker_command_pattern_kill_at_depth(script, depth + 1)
                    {
                        return true;
                    }
                }
                _ => {}
            }
        }
    }
    (searches || (process_list && filters)) && dynamic_signal
}

/// Split just enough shell syntax to distinguish command arguments from
/// redirections. In particular, metacharacters inside a quoted commit message
/// stay inside one word and can never be mistaken for file-creation syntax.
pub(super) fn factory_shell_tokens(command: &str) -> Vec<ShellToken> {
    factory_shell_tokens_with_literals(command).0
}

/// Preserve whether the outer shell can change a word's program structure.
/// Single-quoted words are literal; numeric status/PID parameters cannot inject
/// shell syntax. The effect collector still checks their use as commands/paths.
pub(super) fn factory_shell_tokens_with_literals(command: &str) -> (Vec<ShellToken>, Vec<bool>) {
    factory_shell_tokens_for_projection(command, ShellProjection::Words)
}

pub(super) enum ShellProjection {
    Words,
    Arguments,
    FilesystemEffects,
}

// Argument-only consumers omit attached IO numbers. Security/effect consumers
// retain the original tokens, including every redirect target.
pub(super) struct ShellLexed {
    pub(super) tokens: Vec<ShellToken>,
    pub(super) literals: Vec<bool>,
    /// Byte after each token in the original source, including removed quotes.
    pub(super) ends: Vec<usize>,
    pub(super) unresolved_at: Option<usize>,
    /// Raw parameter bodies: numeric operand checks must retain source quoting.
    pub(super) parameters: Vec<(usize, usize)>,
    /// Each `$NAME` or `${NAME}` the shell expands as written: unescaped and
    /// outside single quotes and any other expansion (cas-9bae).
    pub(super) references: Vec<ShellReference>,
}

/// A simple parameter reference, located in the source and in its token's word.
pub(super) struct ShellReference {
    /// Source offset of the `$`.
    pub(super) at: usize,
    /// Byte range of `$NAME` or `${NAME}` in the token's word.
    pub(super) word: std::ops::Range<usize>,
    pub(super) name: String,
    /// Inside double quotes, so the expansion is not field-split or globbed.
    pub(super) quoted: bool,
}

pub(super) fn factory_shell_tokens_for_projection(
    command: &str,
    projection: ShellProjection,
) -> (Vec<ShellToken>, Vec<bool>) {
    let lexed = factory_shell_lex(command, projection, 0);
    (lexed.tokens, lexed.literals)
}

/// ANSI-C quoting is a constant word part, not a parameter or command
/// substitution. Unsupported escapes, NULs and non-UTF8 bytes stay unresolved
/// so the effect guard refuses them rather than matching a different word.
pub(super) fn shell_ansi_c_word(command: &str, start: usize) -> Option<(String, usize)> {
    let bytes = command.as_bytes();
    if bytes.get(start..start + 2) != Some(b"$'") {
        return None;
    }
    let mut decoded = Vec::new();
    let mut index = start + 2;
    while let Some(&ch) = bytes.get(index) {
        index += 1;
        match ch {
            b'\'' => return Some((String::from_utf8(decoded).ok()?, index)),
            b'\\' => {
                let escape = *bytes.get(index)?;
                index += 1;
                let value = match escape {
                    b'a' => 7, b'b' => 8, b'e' | b'E' => 27, b'f' => 12,
                    b'n' => b'\n', b'r' => b'\r', b't' => b'\t', b'v' => 11,
                    b'\\' | b'\'' | b'"' | b'?' => escape,
                    b'x' | b'0'..=b'7' => {
                        let (radix, limit, mut value, mut digits) = if escape == b'x' {
                            (16, 2, 0, 0)
                        } else {
                            (8, 3, u32::from(escape - b'0'), 1)
                        };
                        while digits < limit {
                            let Some(digit) = bytes.get(index).and_then(|ch| (*ch as char).to_digit(radix)) else { break };
                            value = value * radix + digit;
                            digits += 1;
                            index += 1;
                        }
                        if digits == 0 { return None; }
                        value as u8
                    }
                    _ => return None,
                };
                if value == 0 { return None; }
                decoded.push(value);
            }
            0 => return None,
            _ => decoded.push(ch),
        }
    }
    None
}

/// The same lexer backs ordinary commands and substitution boundaries. Source
/// positions avoid recovering syntax from cooked words or quoted/comment text.
pub(super) fn factory_shell_lex(command: &str, projection: ShellProjection, depth: usize) -> ShellLexed {
    let arguments_only = matches!(projection, ShellProjection::Arguments);
    let project_process_inputs = matches!(projection, ShellProjection::FilesystemEffects);
    let mut tokens = Vec::new();
    let mut literals = Vec::new();
    let mut ends = Vec::new();
    let mut unresolved_at = None;
    let mut parameters = Vec::new();
    let mut references = Vec::new();
    let mut word = String::new();
    let mut literal = true;
    let mut word_quoted = false;
    let mut quote = None;
    let mut escaped = false;
    let mut comment = false;
    // Parameter and arithmetic expansions are word parts, not shell scopes.
    // Keep their source intact so the effect/substitution collectors can still
    // inspect executable substitutions nested inside them.
    struct Expansion {
        start: usize,
        opening: char,
        closing: char,
        balance: usize,
        quote: Option<char>,
        escaped: bool,
    }
    let mut expansions: Vec<Expansion> = Vec::new();
    let push_word = |tokens: &mut Vec<ShellToken>,
                     literals: &mut Vec<bool>,
                     word: &mut String,
                     literal: &mut bool,
                     word_quoted: &mut bool,
                     ends: &mut Vec<usize>, end: usize| {
        // Argument consumers must preserve quoted empty values (e.g. --shuffle '').
        if !word.is_empty() || (arguments_only && *word_quoted) {
            tokens.push(ShellToken::Word(std::mem::take(word)));
            literals.push(*literal);
            ends.push(end);
            *literal = true;
        }
        *word_quoted = false;
    };
    let mut chars = command.char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        if comment {
            if matches!(ch, '\n' | '\r') {
                comment = false;
                push_word(
                    &mut tokens,
                    &mut literals,
                    &mut word,
                    &mut literal,
                    &mut word_quoted,
                    &mut ends, index,
                );
                tokens.push(ShellToken::Operator(';'));
                literals.push(true);
                ends.push(index + ch.len_utf8());
            }
            continue;
        }
        if escaped {
            word.push(ch);
            escaped = false;
            continue;
        }
        // Escaped ${ is literal data inside a double-quoted word. Its braces
        // must not manufacture a parameter quoting context for later text.
        if quote == Some('"') && expansions.is_empty() && ch == '\\'
            && command.as_bytes().get(index + 1..index + 3) == Some(b"${")
        {
            word.push_str("\\$");
            chars.next();
            continue;
        }
        if let Some(expansion) = expansions.last_mut() && expansion.escaped {
            word.push(ch);
            expansion.escaped = false;
            continue;
        }
        let active_quote = expansions.last().map_or(quote, |expansion| expansion.quote);
        // Single quotes inside a double-quoted parameter default differ
        // across Bash modes. Retain potentially active nested operands too.
        if quote == Some('"') && active_quote == Some('\'') && !expansions.is_empty()
            && ch == '$' && command.as_bytes().get(index + 1) == Some(&b'{')
            && command.as_bytes()[..index].iter().rev().take_while(|&&ch| ch == b'\\').count() % 2 == 0
        {
            let end = command[index + 2..].find('}').map_or(command.len(), |end| index + 2 + end);
            parameters.push((index + 2, end));
        }
        // Shell line continuations disappear before word matching, including
        // inside double quotes; single-quoted backslash/newline stays data.
        if active_quote != Some('\'') && ch == '\\'
            && chars.peek().is_some_and(|(_, next)| *next == '\n')
        {
            chars.next();
            continue;
        }
        if quote.is_none() && expansions.is_empty() && ch == '$'
            && chars.peek().is_some_and(|(_, next)| *next == '\'')
        {
            if let Some((decoded, end)) = shell_ansi_c_word(command, index) {
                word.push_str(&decoded);
                for _ in command[index + 1..end].chars() { chars.next(); }
                word_quoted = true;
                continue;
            }
            unresolved_at.get_or_insert(index);
        }
        if active_quote != Some('\'') && ch == '$' {
            let expansion = match command.as_bytes().get(index + 1..) {
                Some([b'{', ..]) => Some(('{', '}', 1, 1)),
                Some([b'[', ..]) => Some(('[', ']', 1, 1)),
                Some([b'(', b'(', ..]) => Some(('(', ')', 2, 2)),
                _ => None,
            };
            if let Some((opening, closing, balance, consumed)) = expansion {
                word.push_str(&command[index..index + consumed + 1]);
                for _ in 0..consumed { chars.next(); }
                expansions.push(Expansion {
                    start: index, opening, closing, balance, quote: None, escaped: false,
                });
                literal = false;
                continue;
            }
        }
        if active_quote != Some('\'') && ch == '`' {
            let bytes = command.as_bytes();
            let mut end = index + 1;
            while end < bytes.len() && bytes[end] != b'`' {
                end += if bytes[end] == b'\\' { 2 } else { 1 };
            }
            if end < bytes.len() {
                let substitution = &command[index..=end];
                // Word scans pair a backslash with the next byte: an odd run
                // (from `\\` or `'\'`) must not swallow this real backquote.
                if word.bytes().rev().take_while(|&byte| byte == b'\\').count() % 2 == 1 {
                    word.push('\\');
                }
                word.push_str(substitution);
                for _ in 1..substitution.chars().count() { chars.next(); }
                literal = false;
                continue;
            }
            unresolved_at.get_or_insert(index);
        }
        // A substitution has its own quoting context: its double quotes must
        // not close the outer word or turn quoted parentheses into scopes.
        // Preserve its source for the recursive effect collector, which still
        // judges both the commands it runs and how its output is used.
        let opens_substitution = chars.peek().is_some_and(|(_, next)| *next == '(');
        let process_input = project_process_inputs
            && ch == '<' && quote.is_none() && expansions.is_empty();
        let quoted_command_substitution = ch == '$' && active_quote != Some('\'')
            && (quote == Some('"') || !expansions.is_empty());
        if opens_substitution && (process_input || quoted_command_substitution) {
            let tail = &command[index..];
            if let Some(end) = shell_effects::literal_cat_heredoc_end(&tail)
                .or_else(|| shell_effects::substitution_end(tail.as_bytes(), 2, depth + 1))
            {
                let substitution = &tail[..=end];
                if process_input {
                    word.push('$');
                    word.push_str(&substitution[1..]);
                } else {
                    word.push_str(substitution);
                }
                for _ in 1..substitution.chars().count() {
                    chars.next();
                }
                literal = false;
                continue;
            } else {
                unresolved_at.get_or_insert(index);
            }
        }
        if let Some(expansion) = expansions.last_mut() {
            word.push(ch);
            match expansion.quote {
                Some(active) if active == ch => expansion.quote = None,
                Some('\'') => {},
                _ if ch == '\\' => expansion.escaped = true,
                Some(_) => {},
                None if matches!(ch, '\'' | '"') => expansion.quote = Some(ch),
                None if ch == expansion.opening => expansion.balance += 1,
                None if ch == expansion.closing => {
                    expansion.balance -= 1;
                    if expansion.balance == 0 {
                        if expansion.opening == '{' {
                            let start = expansion.start;
                            parameters.push((start + 2, index));
                            let name = &command[start + 2..index];
                            if expansions.len() == 1 && is_shell_variable_name(name) {
                                references.push(ShellReference {
                                    at: start,
                                    word: word.len() - (index + 1 - start)..word.len(),
                                    name: name.to_string(),
                                    quoted: quote == Some('"'),
                                });
                            }
                        }
                        expansions.pop();
                    }
                }
                _ => {},
            }
            continue;
        }
        if quote != Some('\'') {
            if ch == '$'
                && chars
                    .peek()
                    .is_some_and(|(_, next)| matches!(next, '?' | '$' | '!'))
            {
                word.push(ch);
                word.push(chars.next().unwrap().1);
                continue;
            }
            if matches!(ch, '$' | '`') || (quote.is_none() && matches!(ch, '*' | '?' | '[')) {
                literal = false;
            }
            if ch == '$'
                && command[index + 1..].starts_with(|ch: char| ch == '_' || ch.is_ascii_alphabetic())
                && command.as_bytes()[..index].iter().rev().take_while(|&&ch| ch == b'\\').count() % 2 == 0
            {
                let name = &command[index + 1..];
                let name = &name[..name.find(|ch: char| ch != '_' && !ch.is_ascii_alphanumeric()).unwrap_or(name.len())];
                references.push(ShellReference {
                    at: index,
                    word: word.len()..word.len() + 1 + name.len(),
                    name: name.to_string(),
                    quoted: quote == Some('"'),
                });
            }
        }
        match quote {
            Some(active) if ch == active => quote = None,
            Some('"') if ch == '\\' && chars.peek().is_some_and(|(_, next)| *next == '"') => {
                // An escaped double quote is word data, not the end of its quote context.
                word.push(chars.next().unwrap().1);
            }
            Some('"') if ch == '\\'
                && chars.peek().is_some_and(|(_, next)| matches!(next, '`' | '\\')) =>
            {
                // Escaped backticks are data; a doubled backslash leaves the
                // next backtick executable. Retain the source escape spelling
                // for consumers that inspect substitutions in dynamic words.
                word.push(ch);
                word.push(chars.next().unwrap().1);
            }
            Some(_) => word.push(ch),
            None => match ch {
                '\\' => {
                    escaped = true;
                    word_quoted = true;
                }
                '\'' | '"' => {
                    quote = Some(ch);
                    word_quoted = true;
                }
                '#' if word.is_empty() => comment = true,
                '>' | '<' | '|' | '&' | ';' | '(' | ')' => {
                    // Only an unquoted number attached to the operator is an
                    // IO descriptor: `2>log`, not the positional `2 >log`.
                    if arguments_only
                        && matches!(ch, '>' | '<')
                        && !word_quoted
                        && !word.is_empty()
                        && word.bytes().all(|c| c.is_ascii_digit())
                    {
                        word.clear();
                    }
                    push_word(
                        &mut tokens,
                        &mut literals,
                        &mut word,
                        &mut literal,
                        &mut word_quoted,
                        &mut ends, index,
                    );
                    tokens.push(ShellToken::Operator(ch));
                    literals.push(true);
                    ends.push(index + ch.len_utf8());
                }
                '\n' | '\r' => {
                    push_word(
                        &mut tokens,
                        &mut literals,
                        &mut word,
                        &mut literal,
                        &mut word_quoted,
                        &mut ends, index,
                    );
                    tokens.push(ShellToken::Operator(';'));
                    literals.push(true);
                    ends.push(index + ch.len_utf8());
                }
                ch if ch.is_whitespace() => push_word(
                    &mut tokens,
                    &mut literals,
                    &mut word,
                    &mut literal,
                    &mut word_quoted,
                    &mut ends, index,
                ),
                _ => word.push(ch),
            },
        }
    }
    if escaped {
        word.push('\\');
    }
    if let Some(expansion) = expansions.first() {
        unresolved_at = Some(unresolved_at.map_or(expansion.start, |at: usize| at.min(expansion.start)));
    }
    push_word(
        &mut tokens,
        &mut literals,
        &mut word,
        &mut literal,
        &mut word_quoted,
        &mut ends, command.len(),
    );
    ShellLexed { tokens, literals, ends, unresolved_at, parameters, references }
}

/// Return shell statements with heredoc bodies and comments removed. Quoted
/// arguments remain one word, so a formatter name in a script string cannot be
/// mistaken for the executable command.
///
/// A `$(…)` that is an argument of a resolved command does not end that command. Its body is a
/// statement of its own, and the words after its `)` stay in the enclosing statement (`echo $(cat
/// f) sed -i x c` runs `echo`). A substitution that may become the command (first word, after an
/// assignment or a wrapper such as `env` or `timeout`), a group or subshell, and an unmatched `)`
/// (a `case` pattern) still end the statement as before.
pub(in super::super) fn shell_statement_words(command: &str) -> Vec<Vec<String>> {
    let shell_command = shell_command_without_heredoc_bodies(command);
    shell_statements_from_tokens(factory_shell_tokens(&shell_command))
}

/// Command arguments for browser selection, without shell redirections. Keep
/// this opt-in: workspace/effect guards must still inspect redirect targets.
pub(in super::super) fn shell_statement_arguments(command: &str) -> Vec<Vec<String>> {
    shell_statement_arguments_with_pipes(command).0
}

/// `shell_statement_arguments` plus, per statement, whether a pipe feeds it.
pub(in super::super) fn shell_statement_arguments_with_pipes(command: &str) -> (Vec<Vec<String>>, Vec<bool>) {
    project_arguments(command, &mut Vec::new())
}

// Keep stdin attached to the receiving statement until we know whether
// the executable reads commands from it. Other redirections never enter argv.
fn project_arguments(command: &str, inputs: &mut Vec<(usize, String)>) -> (Vec<Vec<String>>, Vec<bool>) {
    let mut bodies = command.contains("<<").then(|| shell_heredoc_bodies(command)).into_iter().flatten();
    let command = shell_command_without_heredoc_bodies(command);
    let (tokens, _) = factory_shell_tokens_for_projection(&command, ShellProjection::Arguments);
    let mut tokens = tokens.into_iter().peekable();
    let mut arguments = Vec::new();
    while let Some(token) = tokens.next() {
        if token == ShellToken::Operator('&') && tokens.peek() == Some(&ShellToken::Operator('>')) {
            continue;
        }
        if matches!(token, ShellToken::Operator('>' | '<')) {
            let mut width = 1;
            while matches!(tokens.peek(), Some(ShellToken::Operator('>' | '<' | '&' | '|'))) {
                tokens.next();
                width += 1;
            }
            if let Some(ShellToken::Word(target)) = tokens.peek() {
                if token == ShellToken::Operator('<') {
                    let input = match width {
                        2 => bodies.next(),
                        3 => Some(target.clone()),
                        _ => None,
                    };
                    if let Some(input) = input {
                        inputs.push((arguments.len(), input));
                    }
                }
                tokens.next();
            }
            continue;
        }
        arguments.push(token);
    }
    split_statements(arguments, inputs)
}

pub(super) fn shell_statements_from_tokens(tokens: Vec<ShellToken>) -> Vec<Vec<String>> {
    shell_statements_with_pipes(tokens).0
}

/// Statements plus, for each, whether a single `|` (not `||`) feeds it.
/// Grouping tokens between the pipe and the statement (`| (`) still count.
pub(super) fn shell_statements_with_pipes(tokens: Vec<ShellToken>) -> (Vec<Vec<String>>, Vec<bool>) {
    split_statements(tokens, &mut [])
}

fn split_statements(tokens: Vec<ShellToken>, inputs: &mut [(usize, String)]) -> (Vec<Vec<String>>, Vec<bool>) {
    let mut statements = Vec::new();
    let mut piped = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut separators = String::new();
    let mut words_piped = false;
    // One entry per open `(`: the enclosing statement an argument
    // substitution returns to, or `None` when `)` starts a new statement.
    let mut open: Vec<Option<(Vec<String>, bool)>> = Vec::new();
    let mut redirects = inputs.iter_mut().peekable();
    for (position, token) in tokens.into_iter().enumerate() {
        while redirects.peek().is_some_and(|(at, _)| *at == position) {
            redirects.next().unwrap().0 = statements.len();
        }
        match token {
            ShellToken::Word(word) => {
                if words.is_empty() {
                    words_piped = separators.contains('|') && separators != "||";
                }
                separators.clear();
                words.push(word);
            }
            ShellToken::Operator('(') => {
                let argument_substitution = words.last().is_some_and(|word| word.ends_with('$'))
                    && unwrapped_command_index(&words).is_some_and(|index| index + 1 < words.len());
                if argument_substitution {
                    open.push(Some((std::mem::take(&mut words), words_piped)));
                } else {
                    if !words.is_empty() {
                        statements.push(std::mem::take(&mut words));
                        piped.push(words_piped);
                    }
                    open.push(None);
                }
                separators.push('(');
            }
            ShellToken::Operator(')') => {
                if !words.is_empty() {
                    statements.push(std::mem::take(&mut words));
                    piped.push(words_piped);
                }
                if let Some(Some((enclosing, enclosing_piped))) = open.pop() {
                    words = enclosing;
                    words_piped = enclosing_piped;
                }
                separators.push(')');
            }
            ShellToken::Operator(operator @ (';' | '|' | '&')) => {
                if !words.is_empty() {
                    statements.push(std::mem::take(&mut words));
                    piped.push(words_piped);
                }
                separators.push(operator);
            }
            ShellToken::Operator(_) => {}
        }
    }
    for (at, _) in redirects {
        *at = statements.len();
    }
    if !words.is_empty() {
        statements.push(words);
        piped.push(words_piped);
    }
    // An unclosed argument substitution still reports its enclosing words.
    for (enclosing, enclosing_piped) in open.into_iter().flatten().rev() {
        if !enclosing.is_empty() {
            statements.push(enclosing);
            piped.push(enclosing_piped);
        }
    }
    (statements, piped)
}

pub(in super::super) fn shell_word_basename(word: &str) -> &str {
    std::path::Path::new(word)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(word)
}

/// GNU env options taking a separate value, also at the end of a bundle.
pub(super) fn env_option_takes_value(word: &str) -> bool {
    matches!(word, "--unset" | "--chdir" | "--split-string" | "--argv0")
        || matches!(env_short_value_option(word), "u" | "C" | "S" | "a")
}

fn env_short_value_option(word: &str) -> &str {
    word.strip_prefix('-').unwrap_or_default().trim_start_matches(['i', 'v', '0'])
}

/// `sudo` options whose value is the following word.
pub(super) const SUDO_VALUE_OPTIONS: &[&str] = &[
    "-u", "--user", "-g", "--group", "-C", "--close-from", "-D", "--chdir", "-h", "--host",
    "-p", "--prompt", "-r", "--role", "-t", "--type", "-T", "--command-timeout", "-U",
    "--other-user", "-R", "--chroot",
];

pub(super) fn env_split_string_payload(words: &[String]) -> Option<String> {
    env_split_string_with_index(words).map(|(_, payload)| payload)
}

/// The effect guards need source positions and shell-quoted argv for
/// their text interface. Invocation scanning consumes the argv directly.
pub(super) fn env_split_string_with_index(words: &[String]) -> Option<(usize, String)> {
    if !words.iter().any(|w| w.starts_with('-') && (w.contains('S') || w.starts_with("--split-string"))) {
        return None;
    }
    let mut state = WrapperState { expand: true, ..Default::default() };
    unwrapped_command_index_with_alternatives(words, &mut |_| {}, &mut state);
    let (at, argv) = state.split?;
    Some((words.len() - at, shell_words_as_command(&argv)))
}

#[derive(Clone, Default)]
pub(super) struct ShellEnvironment {
    pub(super) cleared: bool,
    pub(super) changed: Vec<String>,
}

#[derive(Default)]
pub(super) struct WrapperState {
    pub(super) env: ShellEnvironment,
    expand: bool,
    // Distance from the end of argv to the value and the expanded env invocation.
    split: Option<(usize, Vec<String>)>,
}

/// GNU env -S splits operands, never statements. Shell punctuation such
/// as ';' and '|' stays in its word even when it isn't quoted.
fn split_env_words(value: &str) -> Vec<String> {
    let mut argv = vec![String::from("env")];
    let mut word = String::new();
    let mut quote = None;
    let mut started = false;
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        match c {
            '#' if !started => break,
            '\\' if quote != Some('\'') => match chars.next() {
                Some('c') | None => break,
                Some('_') if quote.is_none() => {
                    if started { argv.push(std::mem::take(&mut word)); }
                    started = false;
                    continue;
                }
                Some('_') => word.push(' '),
                Some('n') => word.push('\n'),
                Some('t') => word.push('\t'),
                Some(ch) => word.push(ch),
            },
            '\'' | '"' if quote.is_none() => quote = Some(c),
            _ if quote == Some(c) => quote = None,
            _ if quote.is_none() && c.is_ascii_whitespace() => {
                if started { argv.push(std::mem::take(&mut word)); }
                started = false;
                continue;
            }
            _ => word.push(c),
        }
        started = true;
    }
    if started { argv.push(word); }
    argv
}

pub(in super::super) fn executable_word_index(words: &[String]) -> Option<usize> {
    executable_word_index_with_alternatives(words, &mut |_| {}, &mut WrapperState::default())
}

pub(super) fn executable_word_index_with_alternatives(
    words: &[String],
    alternative: &mut dyn FnMut(usize),
    state: &mut WrapperState,
) -> Option<usize> {
    let mut index = 0;
    while index < words.len() {
        let word = &words[index];
        match shell_word_basename(word) {
            "!" | "{" | "if" | "then" | "else" | "elif" | "do" | "while" | "until" => index += 1,
            "coproc" => {
                index += 1;
                // A name can precede any compound command. Otherwise the
                // policy scanner must inspect both possible command words.
                if words.get(index).is_some_and(|name| is_shell_variable_name(name))
                    && words.get(index + 1).is_some_and(|word| matches!(word.as_str(),
                        "{" | "}" | "(" | "((" | "[[" | "]]" | "while" | "until" | "if"
                        | "then" | "elif" | "else" | "fi" | "for" | "select" | "case" | "in"
                        | "esac" | "do" | "done" | "function" | "coproc" | "time" | "!"))
                {
                    index += 1;
                } else if index + 1 < words.len() {
                    alternative(index + 1);
                }
            }
            "function" => index += 2, // Skip the function name to inspect its body.
            "env" => {
                index += 1;
                while let Some(flag) = words.get(index).filter(|word| word.starts_with('-')) {
                    index += 1;
                    if flag == "--" { break; }
                    let short = env_short_value_option(flag);
                    let flags = &flag[1..flag.len() - short.len()];
                    state.env.cleared |= flag == "-" || flags.contains('i') && !flag.starts_with("--")
                        || (flag.starts_with("--i") && "--ignore-environment".starts_with(flag));
                    let separate = env_option_takes_value(flag);
                    let value = if separate {
                        index += 1;
                        words.get(index - 1)?.as_str()
                    } else {
                        short.get(1..).unwrap_or_default()
                    };
                    if flag == "--split-string" || flag.starts_with("--split-string=") || short.starts_with('S') {
                        if state.expand {
                            let mut argv = split_env_words(flag.strip_prefix("--split-string=").unwrap_or(value));
                            argv.extend_from_slice(&words[index..]);
                            state.split = Some((words.len() - index + 1, argv));
                            return None;
                        }
                    } else if flag == "--unset" || short.starts_with('u') {
                        state.env.changed.push(value.into());
                    } else if let Some(key) = flag.strip_prefix("--unset=") {
                        state.env.changed.push(key.into());
                    }
                }
                while let Some((key, _)) = words.get(index).and_then(|word| word.split_once('=')) {
                    state.env.changed.push(key.to_owned());
                    index += 1;
                }
            }
            "sudo" => {
                state.env.cleared = true;
                index += 1;
                while index < words.len() && words[index].starts_with('-') {
                    if words[index] == "--" {
                        index += 1;
                        break;
                    }
                    index += if SUDO_VALUE_OPTIONS.contains(&words[index].as_str()) {
                        2
                    } else {
                        1
                    };
                }
            }
            "command" | "builtin" => {
                let command = word == "command";
                index += 1;
                while command && let Some(option) = words.get(index)
                    && option.starts_with('-') && option != "--"
                {
                    // Query/invalid flags do not invoke an operand. Repeated
                    // and combined -p flags still select the real command.
                    if option.len() == 1 || !option[1..].bytes().all(|ch| ch == b'p') {
                        return None;
                    }
                    index += 1;
                }
                if words.get(index).is_some_and(|word| word == "--") {
                    index += 1;
                }
            }
            _ if word
                .split_once('=')
                .is_some_and(|(name, _)| is_shell_variable_name(name)) =>
            {
                state.env.changed.push(word.split_once('=').unwrap().0.to_owned());
                index += 1;
            }
            _ => return Some(index),
        }
    }
    None
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ScriptToken {
    Identifier(String),
    String(String),
    /// cas-becd (GH #922): a JavaScript template literal with `${...}`
    /// interpolation, raw. Its value is JavaScript-computed, never a shell
    /// word, so it is resolved by [`script_template_target`], not by the
    /// shell variable expander.
    Template(String),
    Punctuation(char),
}

/// Tokenize only enough Python/JavaScript syntax to identify known write APIs.
/// Comments and string contents are opaque; in particular, `</script>`, Vue
/// interpolation text, and template literals cannot become path tokens.
pub(super) fn script_tokens(script: &str) -> Vec<ScriptToken> {
    let chars: Vec<char> = script.chars().collect();
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if ch.is_whitespace() {
            index += 1;
            continue;
        }
        if ch == '#' {
            while index < chars.len() && chars[index] != '\n' {
                index += 1;
            }
            continue;
        }
        if ch == '/' && chars.get(index + 1) == Some(&'/') {
            index += 2;
            while index < chars.len() && chars[index] != '\n' {
                index += 1;
            }
            continue;
        }
        if ch == '/' && chars.get(index + 1) == Some(&'*') {
            index += 2;
            while index + 1 < chars.len() && !(chars[index] == '*' && chars[index + 1] == '/') {
                index += 1;
            }
            index = (index + 2).min(chars.len());
            continue;
        }
        if matches!(ch, '\'' | '"' | '`') {
            let quote = ch;
            let triple = quote != '`'
                && chars.get(index + 1) == Some(&quote)
                && chars.get(index + 2) == Some(&quote);
            let prefix = if triple { 3 } else { 1 };
            index += prefix;
            let start = index;
            while index < chars.len() {
                if chars[index] == '\\' {
                    index = (index + 2).min(chars.len());
                    continue;
                }
                let closed = if triple {
                    chars.get(index) == Some(&quote)
                        && chars.get(index + 1) == Some(&quote)
                        && chars.get(index + 2) == Some(&quote)
                } else {
                    chars[index] == quote
                };
                if closed {
                    break;
                }
                index += 1;
            }
            let value: String = chars[start..index].iter().collect();
            if quote == '`' && value.contains("${") {
                tokens.push(ScriptToken::Template(value));
            } else {
                tokens.push(ScriptToken::String(value));
            }
            index = (index + prefix).min(chars.len());
            continue;
        }
        if ch == '_' || ch.is_ascii_alphanumeric() || ch == '$' {
            let start = index;
            index += 1;
            while index < chars.len()
                && (chars[index] == '_'
                    || chars[index].is_ascii_alphanumeric()
                    || chars[index] == '$')
            {
                index += 1;
            }
            tokens.push(ScriptToken::Identifier(
                chars[start..index].iter().collect(),
            ));
            continue;
        }
        tokens.push(ScriptToken::Punctuation(ch));
        index += 1;
    }
    tokens
}

pub(super) fn script_assignment_values(tokens: &[ScriptToken]) -> std::collections::HashMap<String, String> {
    let mut assignments = std::collections::HashMap::new();
    for index in 0..tokens.len() {
        let ScriptToken::Identifier(name) = &tokens[index] else {
            continue;
        };
        if !matches!(tokens.get(index + 1), Some(ScriptToken::Punctuation('='))) {
            continue;
        }
        match tokens.get(index + 2) {
            Some(ScriptToken::String(value)) => {
                assignments.insert(name.clone(), value.clone());
            }
            Some(ScriptToken::Identifier(path_type)) if path_type == "Path" => {
                if let Some(ScriptToken::String(value)) = tokens.get(index + 4) {
                    if matches!(tokens.get(index + 3), Some(ScriptToken::Punctuation('('))) {
                        assignments.insert(name.clone(), value.clone());
                    }
                }
            }
            _ => {}
        }
    }
    assignments
}

pub(super) fn script_target_value(
    tokens: &[ScriptToken],
    index: usize,
    assignments: &std::collections::HashMap<String, String>,
) -> Option<String> {
    match tokens.get(index)? {
        ScriptToken::String(value) => Some(value.clone()),
        ScriptToken::Identifier(name) => assignments.get(name).cloned(),
        ScriptToken::Template(raw) => script_template_target(raw, assignments),
        _ => None,
    }
}

/// The containment-checkable form of a template-literal write target such as
/// `${file}.${process.pid}.tmp`.
/// Interpolations naming a string the script assigned are substituted. A
/// target whose location is decided by an unknown value (it starts with an
/// unresolved interpolation) is as opaque as a bare unknown identifier and
/// yields `None`, exactly like `writeFileSync(file)`. Otherwise the static
/// prefix fixes the location (`/tmp/${name}` stays under /tmp, `out/${name}`
/// under the worktree), and each unresolved interpolation after it becomes a
/// neutral path segment so the shell expander never sees JavaScript `${}`.
pub(super) fn script_template_target(
    raw: &str,
    assignments: &std::collections::HashMap<String, String>,
) -> Option<String> {
    let chars: Vec<char> = raw.chars().collect();
    let mut resolved = String::new();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '$' && chars.get(index + 1) == Some(&'{') {
            let mut depth = 0usize;
            let mut end = None;
            for (offset, ch) in chars[index + 1..].iter().enumerate() {
                match ch {
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            end = Some(index + 1 + offset);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            // An unterminated interpolation is not a path we can reason about.
            let end = end?;
            let expression: String = chars[index + 2..end].iter().collect();
            match assignments.get(expression.trim()) {
                Some(value) => resolved.push_str(value),
                None if resolved.is_empty() => return None,
                None => resolved.push('_'),
            }
            index = end + 1;
            continue;
        }
        resolved.push(chars[index]);
        index += 1;
    }
    Some(resolved)
}

pub(super) fn script_call_end(tokens: &[ScriptToken], open: usize) -> Option<usize> {
    if !matches!(tokens.get(open), Some(ScriptToken::Punctuation('('))) {
        return None;
    }
    let mut depth = 0;
    for index in open..tokens.len() {
        match tokens[index] {
            ScriptToken::Punctuation('(') => depth += 1,
            ScriptToken::Punctuation(')') => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}

pub(super) fn script_method_is_write(method: &str) -> bool {
    matches!(
        method,
        "write_text"
            | "write_bytes"
            | "writeFile"
            | "writeFileSync"
            | "appendFile"
            | "appendFileSync"
            | "createWriteStream"
    )
}

pub(super) fn script_node_method_is_write(method: &str) -> bool {
    matches!(
        method,
        "writeFile" | "writeFileSync" | "appendFile" | "appendFileSync" | "createWriteStream"
    )
}

pub(super) fn script_mode_is_write(mode: &str) -> bool {
    mode.starts_with('w') || mode.starts_with('a') || mode.starts_with('x')
}

pub(super) fn script_write_targets(script: &str) -> Vec<String> {
    let tokens = script_tokens(script);
    let assignments = script_assignment_values(&tokens);
    let mut targets = Vec::new();
    for index in 0..tokens.len() {
        let ScriptToken::Identifier(name) = &tokens[index] else {
            continue;
        };
        let Some(ScriptToken::Punctuation('(')) = tokens.get(index + 1) else {
            continue;
        };
        let Some(end) = script_call_end(&tokens, index + 1) else {
            continue;
        };
        if name == "open" {
            let target = script_target_value(&tokens, index + 2, &assignments);
            let mode = script_target_value(&tokens, index + 4, &assignments);
            if mode.as_deref().is_some_and(script_mode_is_write) {
                if let Some(target) = target {
                    targets.push(target);
                }
            }
            continue;
        }
        if name == "Path" {
            let Some(ScriptToken::Punctuation(')')) = tokens.get(end) else {
                continue;
            };
            let Some(ScriptToken::Punctuation('.')) = tokens.get(end + 1) else {
                continue;
            };
            let Some(ScriptToken::Identifier(method)) = tokens.get(end + 2) else {
                continue;
            };
            if script_method_is_write(method) {
                if let Some(target) = script_target_value(&tokens, index + 2, &assignments) {
                    targets.push(target);
                }
            }
            continue;
        }
        if !script_node_method_is_write(name) {
            continue;
        }
        if let Some(target) = script_target_value(&tokens, index + 2, &assignments) {
            targets.push(target);
        }
    }

    // `path.write_text(...)` and `path.open("w")` use the path object on the
    // left of the method call rather than passing the path as an argument.
    for index in 2..tokens.len() {
        let (Some(ScriptToken::Punctuation('.')), Some(ScriptToken::Identifier(method))) =
            (tokens.get(index - 1), tokens.get(index))
        else {
            continue;
        };
        if !script_method_is_write(method) && method != "open" {
            continue;
        }
        let ScriptToken::Identifier(object) = &tokens[index - 2] else {
            continue;
        };
        let Some(ScriptToken::Punctuation('(')) = tokens.get(index + 1) else {
            continue;
        };
        if method == "open"
            && !script_target_value(&tokens, index + 2, &assignments)
                .as_deref()
                .is_some_and(script_mode_is_write)
        {
            continue;
        }
        if let Some(target) = assignments.get(object) {
            targets.push(target.clone());
        }
    }
    targets
}

/// Collect the finite values that are visible in the simple shell forms used
/// by factory workers (`NAME=value` and `for NAME in ...`). This is not a
/// general shell evaluator: an unrecognised or unbound variable remains in the
/// returned path and therefore fails the workspace containment check closed.
pub(super) fn factory_shell_variable_values(
    tokens: &[ShellToken],
) -> std::collections::HashMap<String, Vec<String>> {
    let mut values = std::collections::HashMap::new();
    if let Ok(home) = std::env::var("HOME") {
        values.insert("HOME".to_string(), vec![home]);
    }
    for (at, token) in tokens.iter().enumerate() {
        let ShellToken::Word(word) = token else {
            continue;
        };
        let Some((name, value)) = word.split_once('=') else {
            continue;
        };
        if is_shell_variable_name(name) {
            // Shell assignments expand their RHS using values already bound:
            // `R=/artifacts; P=$R/task; mkdir -p $P` must not leave `$R`
            // inside the target. Unknown values still remain unresolved.
            let expanded = match tokens.get(at + 1) {
                Some(ShellToken::Operator('(')) if value.ends_with('$') => {
                    values.remove(name);
                    continue;
                }
                Some(ShellToken::Operator('(')) if value.is_empty() => {
                    shell_effects::array_elements(&tokens[at + 2..]).iter()
                        .flat_map(|element| expand_factory_shell_word(element, &values)).collect()
                }
                _ => expand_factory_shell_word(value, &values),
            };
            values.insert(name.to_string(), expanded);
        }
    }

    let mut index = 0;
    while index + 3 < tokens.len() {
        let Some(ShellToken::Word(keyword)) = tokens.get(index) else {
            index += 1;
            continue;
        };
        if keyword != "for" {
            index += 1;
            continue;
        }
        let (Some(ShellToken::Word(name)), Some(ShellToken::Word(in_keyword))) =
            (tokens.get(index + 1), tokens.get(index + 2))
        else {
            index += 1;
            continue;
        };
        if !is_shell_variable_name(name) || in_keyword != "in" {
            index += 1;
            continue;
        }
        let mut loop_values = Vec::new();
        let mut cursor = index + 3;
        while cursor < tokens.len() {
            match tokens.get(cursor) {
                Some(ShellToken::Word(word)) if word == "do" => break,
                Some(ShellToken::Operator(';')) | Some(ShellToken::Operator('&')) => break,
                Some(ShellToken::Word(word)) => loop_values.push(word.clone()),
                _ => {}
            }
            cursor += 1;
        }
        if !loop_values.is_empty() {
            values.insert(name.clone(), loop_values);
        }
        index = cursor;
    }
    values
}

pub(super) fn is_shell_variable_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|ch| ch == '_' || ch.is_ascii_alphabetic())
        && chars.all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
}

/// Expand only variables whose values are finite and explicit in the command.
/// The bounded Cartesian product prevents a crafted command from making the
/// hook allocate without limit; retaining the original word on overflow keeps
/// the containment check fail-closed.
pub(in super::super) fn expand_factory_shell_word(
    word: &str,
    values: &std::collections::HashMap<String, Vec<String>>,
) -> Vec<String> {
    const MAX_EXPANSIONS: usize = 64;
    let chars: Vec<char> = word.chars().collect();
    let mut expanded = vec![String::new()];
    let mut index = 0;
    while index < chars.len() {
        if chars[index] != '$' {
            for value in &mut expanded {
                value.push(chars[index]);
            }
            index += 1;
            continue;
        }
        let (end, name) = if chars.get(index + 1) == Some(&'{') {
            let Some(close) = chars[index + 2..].iter().position(|ch| *ch == '}') else {
                for value in &mut expanded {
                    value.push('$');
                }
                index += 1;
                continue;
            };
            let end = index + 2 + close;
            let name: String = chars[index + 2..end].iter().collect();
            let name = match name.split_once('[') {
                Some((base, subscript)) if subscript.ends_with(']') => base.to_string(),
                _ => name,
            };
            (end + 1, name)
        } else if chars.get(index + 1).is_some_and(|ch| ch.is_ascii_digit() || matches!(ch, '@' | '*')) {
            // Unbraced positional parameters are one character: `$10` is `${1}0`.
            (index + 2, chars[index + 1].to_string())
        } else {
            let mut end = index + 1;
            while end < chars.len() && (chars[end] == '_' || chars[end].is_ascii_alphanumeric()) {
                end += 1;
            }
            if end == index + 1 {
                for value in &mut expanded {
                    value.push('$');
                }
                index += 1;
                continue;
            }
            (end, chars[index + 1..end].iter().collect::<String>())
        };
        let Some(replacements) = values.get(&name) else {
            for value in &mut expanded {
                value.extend(chars[index..end].iter().copied());
            }
            index = end;
            continue;
        };
        if replacements.is_empty()
            || expanded.len().saturating_mul(replacements.len()) > MAX_EXPANSIONS
        {
            return vec![word.to_string()];
        }
        let mut next = Vec::with_capacity(expanded.len() * replacements.len());
        for prefix in &expanded {
            for replacement in replacements {
                next.push(format!("{prefix}{replacement}"));
            }
        }
        expanded = next;
        index = end;
    }
    expanded
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct HeredocDelimiter {
    pub(super) operator_start: usize,
    pub(super) value: String,
    pub(super) strip_leading_tabs: bool,
    pub(super) literal_body: bool,
}

#[derive(Default)]
pub(super) struct HeredocHeaderScan {
    pub(super) quote: Option<char>,
    pub(super) in_word: bool,
    pub(super) delimiters: Vec<HeredocDelimiter>,
}

pub(super) fn heredoc_delimiters(command: &str) -> Vec<HeredocDelimiter> {
    let mut scan = HeredocHeaderScan::default();
    let mut offset = 0;
    for line in command.split_inclusive('\n') {
        if scan_heredoc_header(line, offset, &mut scan) {
            scan.in_word = false;
        }
        offset += line.len();
    }
    scan.delimiters
}

pub(super) fn scan_heredoc_header(line: &str, offset: usize, scan: &mut HeredocHeaderScan) -> bool {
    let chars: Vec<char> = line.chars().collect();
    let mut index = 0;

    while index < chars.len() {
        let ch = chars[index];
        match scan.quote {
            Some('$' | '\'') if ch == '\'' => scan.quote = None,
            Some('"') if ch == '"' => scan.quote = None,
            Some('\'') => {},
            _ if ch == '\\' => {
                if chars.get(index + 1) == Some(&'\n') {
                    return false;
                }
                scan.in_word = true;
                index += 2;
                continue;
            }
            Some(_) => {},
            None if ch == '#' && !scan.in_word => break,
            None if ch == '$' && chars.get(index + 1) == Some(&'\'') => {
                scan.quote = Some('$');
                scan.in_word = true;
                index += 2;
                continue;
            }
            None if matches!(ch, '\'' | '"') => {
                scan.quote = Some(ch);
                scan.in_word = true;
            }
            None if ch == '<' && chars.get(index + 1) == Some(&'<') => {
                // `<<<` is a Bash here-string, not a heredoc declaration.
                scan.in_word = false;
                if chars.get(index + 2) == Some(&'<') {
                    index += 3;
                    continue;
                }
                let operator_start = offset + line.char_indices().nth(index).unwrap().0;
                index += 2;
                let strip_leading_tabs = chars.get(index) == Some(&'-');
                if strip_leading_tabs {
                    index += 1;
                }
                while chars.get(index).is_some_and(|ch| ch.is_whitespace()) {
                    index += 1;
                }
                // Bash removes quoting from the entire delimiter word. Any
                // quoted/escaped character makes the complete body literal.
                let mut value = String::new();
                let mut quote = None;
                let mut literal_body = false;
                while let Some(&ch) = chars.get(index) {
                    if quote == Some('\'') {
                        if ch == '\'' { quote = None; } else { value.push(ch); }
                        index += 1;
                    } else if quote == Some('"') {
                        if ch == '"' {
                            quote = None;
                            index += 1;
                        } else if ch == '\\' && chars.get(index + 1)
                            .is_some_and(|next| matches!(next, '$' | '`' | '"' | '\\'))
                        {
                            value.push(chars[index + 1]);
                            index += 2;
                        } else {
                            value.push(ch);
                            index += 1;
                        }
                    } else if matches!(ch, '\'' | '"') {
                        literal_body = true;
                        quote = Some(ch);
                        index += 1;
                    } else if ch == '\\' {
                        literal_body = true;
                        index += 1;
                        if let Some(&next) = chars.get(index) {
                            value.push(next);
                            index += 1;
                        }
                    } else if ch.is_whitespace() || matches!(ch, ';' | '|' | '&' | '<' | '>' | '(' | ')') {
                        break;
                    } else {
                        value.push(ch);
                        index += 1;
                    }
                }
                scan.quote = quote;
                scan.in_word = !value.is_empty() || literal_body;
                if quote.is_none() && scan.in_word {
                    scan.delimiters.push(HeredocDelimiter { operator_start, value, strip_leading_tabs, literal_body });
                }
                continue;
            }
            None => scan.in_word = !ch.is_whitespace() && !matches!(ch, ';' | '|' | '&' | '<' | '>' | '(' | ')'),
        }
        index += 1;
    }

    scan.quote.is_none()
}

pub struct ShellHeredoc<'a> {
    pub(super) header: &'a str,
    pub(super) delimiter: HeredocDelimiter,
    pub(super) only_on_header: bool,
    pub(super) region: std::ops::Range<usize>,
    pub text: &'a str,
    pub terminated: bool,
}

impl ShellHeredoc<'_> {
    pub fn program(&self) -> Option<String> {
        shell_statement_arguments(&self.header[..self.delimiter.operator_start])
            .last()
            .and_then(|words| words.iter().find(|word| !word.contains('=')))
            .map(|word| shell_word_basename(word).to_owned())
    }
}

pub fn shell_heredocs(command: &str) -> Vec<ShellHeredoc<'_>> {
    let mut scan = HeredocHeaderScan::default();
    let mut bodies = Vec::new();
    let mut header_start = 0;
    let mut offset = 0;
    let mut lines = command.split_inclusive('\n');
    while let Some(line) = lines.next() {
        let complete = scan_heredoc_header(line, offset - header_start, &mut scan);
        offset += line.len();
        if !complete {
            continue;
        }
        let header = &command[header_start..offset];
        let only_on_header = scan.delimiters.len() == 1;
        for delimiter in scan.delimiters.drain(..) {
            let body_start = offset;
            let terminator = lines.by_ref().find_map(|line| {
                let start = offset;
                offset += line.len();
                let candidate = line.trim_end_matches('\n').trim_end_matches('\r');
                let candidate = if delimiter.strip_leading_tabs {
                    candidate.trim_start_matches('\t')
                } else {
                    candidate
                };
                (candidate == delimiter.value).then_some(start)
            });
            bodies.push(ShellHeredoc {
                header,
                delimiter,
                only_on_header,
                region: body_start..offset,
                text: &command[body_start..terminator.unwrap_or(offset)],
                terminated: terminator.is_some(),
            });
            if terminator.is_none() {
                break;
            }
        }
        scan.in_word = false;
        header_start = offset;
    }
    bodies
}

/// Remove heredoc bodies before shell-token extraction. Heredoc contents are
/// data for the command receiving them, not shell commands or redirect
/// operands. The declaration line and any shell commands after the delimiter
/// remain available to the workspace guard.
pub(super) fn shell_command_without_heredoc_bodies(command: &str) -> String {
    shell_command_projection(command, false)
}

/// Offset-aware consumers mask body bytes instead of deleting them. Delimiter
/// recognition is identical, including quoted bodies and tab-stripping.
pub(super) fn shell_command_projection(command: &str, preserve_offsets: bool) -> String {
    let mut shell_command = String::new();
    let mut start = 0;
    for body in shell_heredocs(command) {
        shell_command.push_str(&command[start..body.region.start]);
        if preserve_offsets {
            for byte in command[body.region.clone()].bytes() {
                shell_command.push(if matches!(byte, b'\n' | b'\r') { byte as char } else { ' ' });
            }
        }
        start = body.region.end;
    }
    shell_command.push_str(&command[start..]);
    shell_command
}

pub(in super::super) fn shell_heredoc_bodies(command: &str) -> Vec<String> {
    shell_heredocs(command)
        .into_iter()
        .filter(|body| body.terminated)
        .map(|body| body.text.to_owned())
        .collect()
}

/// One heredoc body and how its consumer reads it.
pub(in super::super) struct HeredocBody {
    pub(in super::super) text: String,
    /// Unchanged Python source: the delimiter is quoted (no shell expansion) and
    /// the one command on the introducing line is Python reading `-`.
    pub(in super::super) python_source: bool,
    /// A shell reads the body as commands.
    pub(in super::super) shell_commands: bool,
    /// GH #2556: unexpanded text an `apply_patch` reads as a patch. Nothing runs it.
    pub(in super::super) patch_text: bool,
}

/// Each heredoc body with its consumer. Anything else (an unknown tool, several
/// heredocs on one line) reads or executes the body in a way not judged here,
/// so it is never Python source data.
pub(in super::super) fn shell_heredoc_bodies_with_consumer(command: &str) -> Vec<HeredocBody> {
    shell_heredocs(command)
        .into_iter()
        .filter(|body| body.terminated)
        .map(|body| {
            let (python, shell, patch) = if body.only_on_header {
                heredoc_consumer(body.header)
            } else {
                (false, false, false)
            };
            HeredocBody {
                text: body.text.to_owned(),
                python_source: body.delimiter.literal_body && python,
                shell_commands: shell,
                patch_text: body.delimiter.literal_body && patch,
            }
        })
        .collect()
}

/// `(python_stdin, shell, patch)` for the command a heredoc on `line` feeds:
/// Python reading its program from stdin as the only command, a shell last in
/// the line, or a bare `apply_patch` last in the line with only `cd` before it.
pub(super) fn heredoc_consumer(line: &str) -> (bool, bool, bool) {
    let statements = shell_statement_arguments(line);
    let Some(last) = statements.last() else { return (false, false, false) };
    let Some((executable, args)) = last.split_first() else { return (false, false, false) };
    let name = shell_word_basename(executable);
    let shell = unwrapped_command_index(last).is_some_and(|at| {
        let shell = shell_word_basename(&last[at]);
        matches!(shell, "bash" | "sh" | "zsh" | "dash" | "ksh")
            && matches!(shell_effects::shell_source(shell, &last[at + 1..]), Ok(shell_effects::ShellSource::Stdin))
    });
    let python = statements.len() == 1
        && name.strip_prefix("python").is_some_and(|version| version.chars().all(|c| c.is_ascii_digit() || c == '.'))
        && args.last().is_some_and(|last| last == "-")
        && args.iter().all(|arg| matches!(arg.as_str(), "-" | "-u" | "-B" | "-I" | "-S" | "-s" | "-E"));
    let patch = args.is_empty()
        && matches!(name, "apply_patch" | "applypatch")
        && statements[..statements.len() - 1].iter().all(|words| words.first().is_some_and(|word| word == "cd"));
    (python, shell, patch)
}

/// Extract targets from known script write APIs only. The script itself is
/// opaque to shell tokenization; this bounded parser recognizes Python/Node
/// invocations and never treats arbitrary source strings as filesystem paths.
pub(super) fn script_write_targets_from_command(command: &str) -> Vec<String> {
    let mut heredoc_bodies = shell_heredoc_bodies(command).into_iter();
    let mut targets = Vec::new();
    for words in shell_statement_words(command) {
        let Some(command_index) = executable_word_index(&words) else {
            continue;
        };
        let executable = shell_word_basename(&words[command_index]);
        if !matches!(executable, "python" | "python3" | "node") {
            continue;
        }
        let args = &words[command_index + 1..];
        let script = args.windows(2).find_map(|pair| {
            if matches!(pair[0].as_str(), "-c" | "-e") {
                Some(pair[1].clone())
            } else {
                None
            }
        });
        let script = script.or_else(|| {
            args.iter()
                .position(|arg| arg == "-")
                .and_then(|_| heredoc_bodies.next())
        });
        if let Some(script) = script {
            targets.extend(script_write_targets(&script));
        }
    }
    targets
}

/// Every command a shell command line runs, as `(basename, args)`, through the same unwrapping as
/// [`cas_invocations`]: wrappers and leading `VAR=val`, and `sh -c` / `eval` payloads recursively.
/// Shared with the worker-denied CLI guard.
pub(in super::super) fn shell_invocations(command: &str) -> Vec<(String, Vec<String>)> {
    scan_shell_invocations(command).commands
}

pub fn shell_command_invocations(command: &str) -> Vec<(String, Vec<String>)> {
    let mut scan = ShellInvocationScan {
        arguments_only: true,
        ..Default::default()
    };
    collect_shell_invocations(command, 0, &mut scan);
    scan.commands
}

pub(in super::super) fn shell_invocations_and_assignments(command: &str) -> (Vec<(String, Vec<String>)>, Vec<String>) {
    let scan = scan_shell_invocations(command);
    let assignments = scan
        .statements
        .into_iter()
        .flat_map(|words| {
            let end = match unwrapped_command_index(&words) {
                Some(index)
                    if !matches!(
                        shell_word_basename(&words[index]),
                        "export" | "declare" | "typeset" | "local" | "readonly"
                    ) =>
                {
                    index
                }
                _ => words.len(),
            };
            words.into_iter().take(end)
        })
        .filter(|word| word.split_once('=').is_some_and(|(name, _)| is_shell_variable_name(name)))
        .collect();
    (scan.commands, assignments)
}

/// What one scan of a shell command line reaches. `commands` are the
/// executables after wrapper unwrapping; `statements` are every statement's
/// raw words, including assignment prefixes, in the line itself and in every
/// nested text the scan opens: substitution bodies (quoted or not, backticks,
/// expanding heredocs), `sh -c` and `eval` payloads, and `env -S` strings.
/// `unread` holds payloads nested past the recursion bound, which the scan
/// did not read; guards judging executed commands refuse them.
#[derive(Default)]
pub(super) struct ShellInvocationScan {
    pub(super) arguments_only: bool,
    pub(super) refuse: Option<fn(&str, &[String], &ShellEnvironment) -> bool>,
    pub(super) refused: bool,
    pub(super) commands: Vec<(String, Vec<String>)>,
    pub(super) statements: Vec<Vec<String>>,
    pub(super) unresolved_heredoc: bool,
    pub(super) unresolved_ansi_c: bool,
    pub(super) unread: Vec<String>,
}

/// What a guard names when [`ShellInvocationScan::unread`] is not empty.
pub(super) const NESTED_TOO_DEEP: &str = "a shell payload nested too deeply to inspect";

pub(super) fn scan_shell_invocations(command: &str) -> ShellInvocationScan {
    let mut scan = ShellInvocationScan::default();
    collect_shell_invocations(command, 0, &mut scan);
    scan
}

pub(super) fn collect_shell_invocations(command: &str, depth: usize, found: &mut ShellInvocationScan) {
    scan_script(command, depth, found, ShellEnvironment::default(), None);
}

// Only an executing stdin reader can turn a pipe or redirect into code.
// Keep unresolvable output separate, so arguments to other readers stay inert.
type ShellInput = Result<String, String>;

fn scan_script(
    command: &str, depth: usize, found: &mut ShellInvocationScan,
    mut inherited: ShellEnvironment, stdin: Option<&ShellInput>,
) {
    if depth > 3 {
        found.unread.push(command.to_string());
        if let Some(Ok(text) | Err(text)) = stdin { found.unread.push(text.clone()); }
        return;
    }
    let substitutions = shell_substitutions(command);
    found.unresolved_heredoc |= substitutions.unresolved_heredoc;
    found.unresolved_ansi_c |= substitutions.unresolved_ansi_c;
    let mut redirects = Vec::new();
    let (statements, piped) = if found.arguments_only {
        project_arguments(command, &mut redirects)
    } else {
        (shell_statement_words(command), Vec::new())
    };
    let mut pipe = None;
    for (line, words) in statements.into_iter().enumerate() {
        let incoming = pipe.take();
        let redirect = redirects.iter().rev().find(|(at, _)| *at == line).map(|(_, text)| Ok(text.clone()));
        let input = redirect.as_ref().or(incoming.as_ref()).or(stdin);
        let mut visited = Vec::new();
        let mut pending = vec![(words, inherited.clone(), 0)];
        while let Some((argv, env, splits)) = pending.pop() {
            found.statements.push(argv.clone());
            let mut state = WrapperState { env, expand: true, split: None };
            let index = unwrapped_command_index_with_alternatives(
                &argv, &mut |offset| {
                    let suffix = &argv[offset..];
                    if !visited.contains(&(splits, suffix.len())) {
                        visited.push((splits, suffix.len()));
                        pending.push((suffix.to_vec(), inherited.clone(), splits));
                    }
                }, &mut state,
            );
            if let Some((_, expanded)) = state.split {
                if splits < 4 {
                    pending.push((expanded, state.env, splits + 1));
                } else {
                    found.unread.push(expanded.join(" "));
                }
                continue;
            }
            let Some(index) = index else {
                if argv.iter().all(|word| word.contains('=')) {
                    inherited = state.env;
                }
                continue;
            };
            let args = &argv[index + 1..];
            let name = shell_word_basename(&argv[index]);
            if piped.get(line + 1) == Some(&true) {
                pipe = pipe_output(name, args, input);
            }
            if let Some(refuse) = found.refuse {
                found.refused |= refuse(name, args, &state.env);
            }
            match name {
                "unset" | "export" | "declare" | "typeset" | "local" | "readonly" => {
                    inherited.changed.extend(args.iter().map(|arg| arg.split('=').next().unwrap().to_owned()));
                }
                "sh" | "bash" | "zsh" | "dash" | "ksh" => {
                    use shell_effects::ShellSource;
                    match shell_effects::shell_source(name, args) {
                        Ok(ShellSource::Command(at)) => {
                            scan_script(&args[at], depth + 1, found, state.env, input);
                        }
                        Ok(ShellSource::Rejected) => {}
                        Ok(ShellSource::Script(i)) if !matches!(args[i].as_str(), "/dev/stdin" | "/dev/fd/0") => {}
                        Err(_) => {
                            if let Some(payload) = shell_command_payload(args) {
                                scan_script(payload, depth + 1, found, state.env, input);
                            } else if let Some(Ok(text) | Err(text)) = input {
                                found.unread.push(text.clone());
                            }
                        }
                        _ => match input {
                            Some(Ok(text)) => scan_script(text, depth + 1, found, state.env, None),
                            Some(Err(text)) => found.unread.push(text.clone()),
                            None => {}
                        }
                    }
                }
                "script" | "su" | "runuser" => {
                    state.env.cleared |= name != "script";
                    for (position, arg) in args.iter().enumerate() {
                        let flags_c = arg.starts_with('-') && !arg.starts_with("--") && arg.contains('c');
                        if (flags_c || arg == "--command") && let Some(payload) = args.get(position + 1) {
                            scan_script(payload, depth + 1, found, state.env.clone(), input);
                        }
                    }
                }
                "eval" => {
                    let parts = if args.first().is_some_and(|arg| arg == "--") { &args[1..] } else { args };
                    scan_script(&parts.join(" "), depth + 1, found, state.env, input);
                }
                _ => {}
            }
            found.commands.push((name.to_string(), args.to_vec()));
        }
    }
    for body in &substitutions.bodies {
        scan_script(body, depth + 1, found, inherited.clone(), stdin);
    }
}

fn pipe_output(name: &str, args: &[String], input: Option<&ShellInput>) -> Option<ShellInput> {
    match name {
        "cat" if args.iter().all(|a| a == "-") => input.cloned(),
        "echo" => {
            let start = args.iter().take_while(|a| matches!(a.as_str(), "-n" | "-e" | "-E")).count();
            Some(Ok(args[start..].join(" ")))
        }
        "printf" if args.first().is_none_or(|arg| arg != "-v") => {
            let args = if args.first().is_some_and(|arg| arg == "--") { &args[1..] } else { args };
            Some(literal_printf(args).ok_or_else(|| args.join(" ")))
        }
        _ => None,
    }
}

// Render literal string fields in order, repeating the format as printf
// does. Other conversions and dynamic formats remain unresolved.
fn literal_printf(args: &[String]) -> Option<String> {
    let (format, values) = args.split_first()?;
    if format.contains(['$', '`']) { return None; }
    let mut values = values.iter();
    let mut output = String::new();
    loop {
        let before = values.len();
        let mut chars = format.chars();
        while let Some(ch) = chars.next() {
            match ch {
                '%' => match chars.next()? {
                    '%' => output.push('%'),
                    's' => if let Some(value) = values.next() { output.push_str(value); },
                    _ => return None,
                }
                '\\' => output.push(match chars.next()? {
                    'n' => '\n', 't' => '\t', '\\' => '\\', _ => return None,
                }),
                _ => output.push(ch),
            }
            if output.len() > 65536 { return None; }
        }
        if values.len() == 0 || values.len() == before { return Some(output); }
    }
}

pub(super) fn shell_command_payload(args: &[String]) -> Option<&str> {
    match shell_effects::shell_source("sh", args) {
        Ok(shell_effects::ShellSource::Command(at)) => Some(&args[at]),
        // Other shells accept options outside the shared sh grammar.
        Err(_) => args.iter().position(|arg| {
            arg == "--command" || (arg.starts_with('-') && !arg.starts_with("--") && arg.contains('c'))
        }).and_then(|i| args[i + 1..].iter().find(|word| *word != "--")).map(String::as_str),
        _ => None,
    }
}

/// Command text one shell line runs through substitution, for every guard
/// that inspects executed commands. Expanding heredoc bodies contribute only
/// their substitutions; literal bodies are data. Each flag marks text that
/// could not be bounded, which callers must refuse rather than skip. An
/// unterminated `$(` is a syntax error; the workspace contract names it.
#[derive(Default)]
pub(in super::super) struct ShellSubstitutions {
    pub(in super::super) bodies: Vec<String>,
    pub(in super::super) unresolved_heredoc: bool,
    pub(in super::super) unresolved_ansi_c: bool,
}

pub(in super::super) fn shell_substitutions(command: &str) -> ShellSubstitutions {
    let mut found = ShellSubstitutions::default();
    let projected = shell_command_without_heredoc_bodies(command);
    for body in shell_heredocs(command) {
        if body.terminated && !body.delimiter.literal_body {
            collect_heredoc_substitutions(body.text, &mut found);
        }
    }
    collect_shell_substitutions(&projected, &mut found);
    found
}

/// Inspect substitutions before word projection removes quote provenance.
/// Parameter/arithmetic word parts can contain executable substitutions even
/// when the outer word is unquoted; their source must remain inspectable.
pub(super) fn collect_shell_substitutions(command: &str, found: &mut ShellSubstitutions) {
    let bytes = command.as_bytes();
    let mut index = 0;
    let mut quote = None;
    let mut word_start = true;
    while index < bytes.len() {
        let ch = bytes[index];
        if quote == Some(b'\'') {
            if ch == b'\'' {
                quote = None;
            }
            index += 1;
            continue;
        }
        if ch == b'\\' {
            // A line continuation does not begin a new word or comment.
            if bytes.get(index + 1) != Some(&b'\n') {
                word_start = false;
            }
            index += 2;
            continue;
        }
        if ch == b'"' || (ch == b'\'' && quote.is_none()) {
            quote = if quote.is_some() { None } else { Some(ch) };
            word_start = false;
            index += 1;
            continue;
        }
        if ch == b'#' && quote.is_none() && word_start {
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            continue;
        }
        if quote.is_none() && bytes.get(index..index + 2) == Some(b"$'") {
            let Some((_, end)) = shell_ansi_c_word(command, index) else {
                found.unresolved_ansi_c = true;
                break;
            };
            index = end;
            word_start = false;
            continue;
        }
        let (start, end) = if bytes.get(index..index + 2) == Some(b"$(") {
            let end = shell_effects::literal_cat_heredoc_end(&command[index..])
                .map(|end| index + end)
                .or_else(|| shell_effects::substitution_end(bytes, index + 2, 0));
            (index + 2, end)
        } else if ch == b'`' {
            let start = index + 1;
            let mut end = start;
            while end < bytes.len() && bytes[end] != b'`' {
                end += if bytes[end] == b'\\' { 2 } else { 1 };
            }
            (start, (end < bytes.len()).then_some(end))
        } else {
            if quote.is_none() {
                word_start = ch.is_ascii_whitespace()
                    || matches!(ch, b'(' | b')' | b';' | b'|' | b'&' | b'<' | b'>');
            }
            index += 1;
            continue;
        };
        let Some(end) = end else { break };
        found.bodies.push(if ch == b'`' {
            shell_effects::backquote_body(&command[start..end])
        } else {
            command[start..end].to_string()
        });
        word_start = false;
        index = end + 1;
    }
}

/// Expanding heredoc text is data except for substitutions. Quotes in its
/// body do not suppress expansion; escaped markers and quoted delimiters do.
pub(super) fn collect_heredoc_substitutions(body: &str, found: &mut ShellSubstitutions) {
    // The shell removes unescaped backslash-newline pairs before expanding
    // the body. Preserve escaped backslashes so marker escaping stays exact.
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
    let bytes = logical.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\' {
            index += 2;
            continue;
        }
        let (start, end) = if bytes.get(index..index + 2) == Some(b"$(") {
            let end = shell_effects::literal_cat_heredoc_end(&logical[index..])
                .map(|end| index + end)
                .or_else(|| shell_effects::substitution_end(bytes, index + 2, 0));
            (index + 2, end)
        } else if bytes[index] == b'`' {
            let start = index + 1;
            let mut end = start;
            while end < bytes.len() && bytes[end] != b'`' {
                end += if bytes[end] == b'\\' { 2 } else { 1 };
            }
            (start, (end < bytes.len()).then_some(end))
        } else {
            index += 1;
            continue;
        };
        let Some(end) = end else {
            found.unresolved_heredoc = true;
            break;
        };
        found.bodies.push(if bytes[index] == b'`' {
            shell_effects::backquote_body(&logical[start..end])
        } else {
            logical[start..end].to_string()
        });
        index = end + 1;
    }
}
