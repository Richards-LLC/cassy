//! Fixed waits and long literal assertions in test code, read from syntax.
//!
//! A false refusal costs more than a miss, so anything ambiguous is no hit:
//! polling loops, fake clocks, delays a mock or spawned task simulates, races
//! and deadlines, fixture files, and code under a parse error.
use crate::qa_evidence::{is_js_test_file, reason_after};
use regex::Regex;
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::LazyLock;
use tree_sitter::{Node, Parser};

/// Same-line (or preceding-line) escape for a deliberate fixed wait.
pub const ALLOW_WAIT: &str = "cas-allow-wait:";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    WaitForTimeout,
    NetworkIdle,
    ScriptSleep,
    RustSleep,
    LongLiteral,
}

impl Kind {
    pub const ALL: [Kind; 5] =
        [Kind::WaitForTimeout, Kind::NetworkIdle, Kind::ScriptSleep, Kind::RustSleep, Kind::LongLiteral];

    pub fn name(self) -> &'static str {
        match self {
            Kind::WaitForTimeout => "waitForTimeout",
            Kind::NetworkIdle => "networkidle",
            Kind::ScriptSleep => "JS sleep",
            Kind::RustSleep => "Rust sleep",
            Kind::LongLiteral => "long literal assertion",
        }
    }

    pub fn is_wait(self) -> bool {
        self != Kind::LongLiteral
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Hit {
    pub line: usize,
    pub kind: Kind,
    /// The `cas-allow-wait:` text beside the wait; empty when it states no reason.
    pub allowed: Option<String>,
}

/// Longest literal an assertion may pin before it is reported.
const LONG_LITERAL: usize = 40;

static FAKE_CLOCK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"useFakeTimers|fakeTimers|FakeTimers|clock\.(?:install|runFor|fastForward)|timers\.enable|start_paused|time::pause\s*\(").unwrap()
});
static TEST_ATTRIBUTE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^#!?\[\s*(?:cfg\s*\(\s*(?:all\s*\(\s*)?test\b|(?:\w+::)*(?:test|rstest|test_case)\b)").unwrap()
});
static RUST_SLEEP_IMPORT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"use\s+(?:std::thread|tokio::time)::(?:sleep\s*;|\{[^}]*\bsleep\b)").unwrap());
static TEST_FRAMEWORK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"@playwright/test|node:test|vitest|@jest/|\bexpect\s*\(").unwrap());
static TEST_CALLBACK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:\w+\.)?(?:test|it|describe|suite|specify|setup|before|after|beforeEach|afterEach|beforeAll|afterAll)(?:\.\w+)*$|\.(?:step|evaluate)$").unwrap()
});

fn fixture(path: &str) -> bool {
    path.split('/').any(|part| {
        matches!(part, "fixtures" | "fixture" | "__fixtures__" | "testdata" | "mocks" | "__mocks__" | "node_modules" | "vendor" | "dist")
    })
}

fn rust_test_file(path: &str) -> bool {
    path.split('/').any(|part| {
        let name = part.strip_suffix(".rs").unwrap_or(part);
        name == "tests" || name.ends_with("_tests") || (name.ends_with("_test") && name != part)
    })
}

/// A script that only sits in a test directory must also use a test framework.
fn script_test_file(path: &str, source: &str) -> bool {
    let file = path.rsplit('/').next().unwrap_or(path);
    is_js_test_file(path) && (file.contains(".spec.") || file.contains(".test.") || TEST_FRAMEWORK.is_match(source))
}

/// Hits in one source file, in line order. A file that is not test code has none.
pub fn scan(path: &str, source: &str) -> Vec<Hit> {
    let rust = path.ends_with(".rs");
    if fixture(path) || !(rust || script_test_file(path, source)) {
        return Vec::new();
    }
    let language = if rust {
        tree_sitter_rust::LANGUAGE.into()
    } else if path.ends_with("ts") {
        tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()
    } else {
        tree_sitter_typescript::LANGUAGE_TSX.into()
    };
    let mut parser = Parser::new();
    if parser.set_language(&language).is_err() {
        return Vec::new();
    }
    let Some(tree) = parser.parse(source, None) else { return Vec::new() };
    let mut scanner = Scanner {
        source,
        fake_clock: FAKE_CLOCK.is_match(source),
        bare_rust_sleep: rust && RUST_SLEEP_IMPORT.is_match(source),
        hits: Vec::new(),
    };
    if rust {
        let test_file = rust_test_file(path) || source.lines().any(|line| line.starts_with("#![cfg(test)]"));
        scanner.rust(tree.root_node(), test_file);
    } else {
        scanner.script(tree.root_node());
    }
    scanner.hits.sort_by_key(|hit| (hit.line, hit.kind));
    scanner.hits
}

/// Count of each kind over the tracked files of a checkout.
pub fn inventory(repo: &Path) -> Option<BTreeMap<Kind, usize>> {
    let output = crate::bounded_process::Command::new("git").args(["ls-files", "-z"]).current_dir(repo).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let mut counts: BTreeMap<Kind, usize> = Kind::ALL.into_iter().map(|kind| (kind, 0)).collect();
    for path in String::from_utf8_lossy(&output.stdout).split('\0') {
        if path.ends_with(".rs") || is_js_test_file(path) {
            let source = std::fs::read_to_string(repo.join(path)).unwrap_or_default();
            for hit in scan(path, &source) {
                *counts.entry(hit.kind).or_default() += 1;
            }
        }
    }
    Some(counts)
}

fn children(node: Node<'_>) -> Vec<Node<'_>> {
    node.named_children(&mut node.walk()).collect()
}

fn exits_early(node: Node<'_>) -> bool {
    children(node).into_iter().any(|child| {
        matches!(
            child.kind(),
            "break_expression" | "return_expression" | "try_expression" | "break_statement" | "return_statement"
        ) || exits_early(child)
    })
}

/// A helper that sleeps and then answers is a slow dependency, not a wait.
fn returns_value(node: Node<'_>) -> bool {
    children(node).into_iter().any(|child| {
        (child.kind() == "return_statement" && child.named_child(0).is_some_and(|value| value.kind() != "new_expression"))
            || returns_value(child)
    })
}

/// Enough words to be a sentence rather than an identifier, path or payload.
fn long_text(literal: &str) -> bool {
    let words: Vec<&str> = literal.split_whitespace().collect();
    let plain = words.iter().filter(|word| {
        word.trim_matches(|c: char| c.is_ascii_punctuation()).chars().all(|c| c.is_alphabetic() || "'’-".contains(c))
    });
    literal.chars().count() > LONG_LITERAL && words.len() >= 6 && plain.count() * 5 >= words.len() * 4
}

struct Scanner<'a> {
    source: &'a str,
    fake_clock: bool,
    bare_rust_sleep: bool,
    hits: Vec<Hit>,
}

impl<'a> Scanner<'a> {
    fn text(&self, node: Node<'_>) -> &'a str {
        &self.source[node.byte_range()]
    }

    fn field(&self, node: Node<'_>, name: &str) -> &'a str {
        node.child_by_field_name(name).map_or("", |child| self.text(child))
    }

    fn push(&mut self, node: Node<'_>, kind: Kind) {
        let line = node.start_position().row;
        let mut statement = node;
        while !statement.kind().ends_with("_statement") && !statement.kind().ends_with("_declaration")
            && let Some(parent) = statement.parent()
        {
            statement = parent;
        }
        let lines: Vec<&str> = self.source.lines().collect();
        let first = statement.start_position().row;
        let marker = |row: usize| lines.get(row).and_then(|text| {
            let (code, _) = text.split_once(ALLOW_WAIT)?;
            (code.contains("//") || code.contains("/*")).then(|| reason_after(text, ALLOW_WAIT).unwrap_or_default())
        });
        let allowed = kind.is_wait().then(|| {
            marker(line)
                .or_else(|| line.checked_sub(1).and_then(marker))
                .or_else(|| first.checked_sub(1).and_then(marker))
        }).flatten();
        self.hits.push(Hit { line: line + 1, kind, allowed });
    }

    fn rust(&mut self, node: Node<'_>, in_test: bool) {
        let mut attributed = false;
        for child in children(node) {
            match child.kind() {
                "ERROR" => continue,
                "attribute_item" => {
                    attributed |= TEST_ATTRIBUTE.is_match(self.text(child));
                    continue;
                }
                "line_comment" | "block_comment" => continue,
                _ => {}
            }
            let child_test = in_test || attributed;
            attributed = false;
            if child_test {
                match child.kind() {
                    "call_expression" if self.rust_delay(child) => self.push(child, Kind::RustSleep),
                    "macro_invocation" => self.rust_assertion(child),
                    _ => {}
                }
            }
            self.rust(child, child_test);
        }
    }

    fn rust_delay(&self, call: Node<'_>) -> bool {
        let blocking = match self.field(call, "function") {
            "thread::sleep" | "std::thread::sleep" => true,
            "tokio::time::sleep" | "time::sleep" => false,
            "sleep" if self.bare_rust_sleep => {
                call.parent().is_none_or(|parent| parent.kind() != "await_expression")
            }
            _ => return false,
        };
        let statement = if blocking { Some(call) } else { call.parent().filter(|parent| parent.kind() == "await_expression") };
        if (!blocking && self.fake_clock)
            || statement.and_then(|node| node.parent()).is_none_or(|parent| !matches!(parent.kind(), "expression_statement" | "block"))
        {
            return false;
        }
        let mut node = call;
        while let Some(parent) = node.parent() {
            match parent.kind() {
                "loop_expression" | "while_expression" => return false,
                "for_expression" if exits_early(parent) => return false,
                "async_block" if self.blocked_on(parent) => node = parent,
                "closure_expression" | "async_block" => return false,
                "function_item" => return (self.is_test_function(parent) || parent.child_by_field_name("return_type").is_none())
                    && parent
                        .parent()
                        .and_then(|list| list.parent())
                        .is_none_or(|item| item.kind() != "impl_item" || item.child_by_field_name("trait").is_none()),
                _ => node = parent,
            }
        }
        false
    }

    fn blocked_on(&self, block: Node<'_>) -> bool {
        block
            .parent()
            .filter(|parent| parent.kind() == "arguments")
            .and_then(|arguments| arguments.parent())
            .is_some_and(|call| self.field(call, "function").ends_with("block_on"))
    }

    fn is_test_function(&self, function: Node<'_>) -> bool {
        let mut sibling = function.prev_named_sibling();
        while let Some(node) = sibling.filter(|node| matches!(node.kind(), "attribute_item" | "line_comment" | "block_comment")) {
            if TEST_ATTRIBUTE.is_match(self.text(node)) && !self.text(node).contains("cfg") {
                return true;
            }
            sibling = node.prev_named_sibling();
        }
        false
    }

    fn rust_assertion(&mut self, call: Node<'_>) {
        let equality = match self.field(call, "macro") {
            "assert_eq" => true,
            "assert" => false,
            _ => return,
        };
        let Some(tokens) = children(call).into_iter().find(|child| child.kind() == "token_tree") else { return };
        let mut argument = 0;
        let mut searched = false;
        for token in tokens.children(&mut tokens.walk()) {
            match token.kind() {
                "," => argument += 1,
                "string_literal" | "raw_string_literal" if equality && argument < 2 => self.literal(token),
                "token_tree" if !equality && argument == 0 && searched => {
                    if let [literal] = children(token)[..] {
                        self.literal(literal);
                    }
                }
                _ => {}
            }
            searched = matches!(self.text(token), "contains" | "starts_with" | "ends_with");
        }
    }

    fn literal(&mut self, node: Node<'_>) {
        if matches!(node.kind(), "string" | "string_literal" | "raw_string_literal" | "template_string")
            && children(node).iter().all(|part| part.kind() != "template_substitution")
            && long_text(self.text(node).trim_matches(|c| "r#\"'`".contains(c)))
        {
            self.push(node, Kind::LongLiteral);
        }
    }

    fn script(&mut self, node: Node<'_>) {
        for child in children(node) {
            match child.kind() {
                "ERROR" => continue,
                "call_expression" => self.script_call(child),
                "new_expression" if self.promise_sleep(child) => {
                    let timer = self.timer(child).expect("promise_sleep found its timer");
                    self.push(timer, Kind::ScriptSleep);
                }
                "pair" if self.field(child, "key") == "waitUntil" => {
                    if let Some(value) = child.child_by_field_name("value") {
                        self.network_idle(value);
                    }
                }
                _ => {}
            }
            self.script(child);
        }
    }

    fn network_idle(&mut self, value: Node<'_>) {
        if value.kind() == "string"
            && matches!(self.text(value).trim_matches(['"', '\'']), "networkidle" | "networkidle0" | "networkidle2")
        {
            self.push(value, Kind::NetworkIdle);
        }
    }

    fn script_call(&mut self, call: Node<'_>) {
        let function = self.field(call, "function");
        let method = function.rsplit('.').next().unwrap_or_default();
        let member = method != function;
        let arguments = call.child_by_field_name("arguments").map(children).unwrap_or_default();
        match method {
            "waitForTimeout"
                if member
                    && call.parent().is_some_and(|parent| parent.kind() != "array")
                    && self.runs_in_test(call, false) => self.push(
                call.child_by_field_name("function")
                    .and_then(|callee| callee.child_by_field_name("property"))
                    .unwrap_or(call),
                Kind::WaitForTimeout,
            ),
            "waitForLoadState" if member => {
                if let Some(state) = arguments.first() {
                    self.network_idle(*state);
                }
            }
            "sleep" | "delay" | "setTimeout"
                if !member
                    && arguments.len() == 1
                    && self.text(arguments[0]) != "0"
                    && !self.fake_clock
                    && call.parent().is_some_and(|parent| {
                        parent.kind() == "await_expression"
                            && parent.parent().is_some_and(|outer| outer.kind() == "expression_statement")
                    })
                    && self.runs_in_test(call, true) =>
            {
                self.push(call, Kind::ScriptSleep)
            }
            "toBe" | "toEqual" | "toStrictEqual" | "toHaveText" | "toContainText" | "toContain" if member => {
                if let Some(expected) = arguments.first() {
                    self.literal(*expected);
                }
            }
            "equal" | "strictEqual" | "deepEqual" | "deepStrictEqual" if member => {
                for argument in arguments.into_iter().take(2) {
                    self.literal(argument);
                }
            }
            _ => {}
        }
    }

    /// The only call in `new Promise((resolve) => setTimeout(resolve, ms))`.
    fn timer<'t>(&self, promise: Node<'t>) -> Option<Node<'t>> {
        let executor = *children(promise.child_by_field_name("arguments")?).first()?;
        let resolve = executor
            .child_by_field_name("parameter")
            .or_else(|| children(executor.child_by_field_name("parameters")?).first().copied())?;
        let resolve = self.text(resolve).split(':').next()?.trim_end_matches('?').trim();
        let mut body = executor.child_by_field_name("body")?;
        while matches!(body.kind(), "statement_block" | "expression_statement") {
            let [only] = children(body)[..] else { return None };
            body = only;
        }
        if body.kind() != "call_expression"
            || !matches!(self.field(body, "function"), "setTimeout" | "window.setTimeout" | "globalThis.setTimeout")
        {
            return None;
        }
        let [callback, ms] = children(body.child_by_field_name("arguments")?)[..] else { return None };
        let compact: String = self.text(callback).split_whitespace().collect();
        let resolves = compact == resolve
            || compact == format!("()=>{resolve}()")
            || compact == format!("()=>{resolve}(undefined)");
        (resolves && self.text(ms) != "0").then_some(body)
    }

    fn promise_sleep(&self, promise: Node<'_>) -> bool {
        if self.fake_clock || self.field(promise, "constructor") != "Promise" {
            return false;
        }
        let Some(timer) = self.timer(promise) else { return false };
        let awaited = promise.parent().is_some_and(|parent| parent.kind() == "await_expression");
        let literal = timer
            .child_by_field_name("arguments")
            .and_then(|arguments| children(arguments).last().copied())
            .is_some_and(|ms| ms.kind() == "number");
        let returned = promise
            .parent()
            .is_some_and(|parent| matches!(parent.kind(), "arrow_function" | "return_statement"));
        (awaited || (literal && returned)) && self.runs_in_test(promise, true)
    }

    /// `it(name, cb)`; `it.each(rows)(name, cb)` or `it.each`rows`(name, cb)`,
    /// whose callee is itself a call; or a project's own alias or stage helper,
    /// known by its title in words: an event, route or module name has no spaces.
    fn registers_test(&self, call: Node<'_>) -> bool {
        let mut callee = call.child_by_field_name("function");
        while let Some(inner) = callee.filter(|callee| callee.kind() == "call_expression") {
            callee = inner.child_by_field_name("function");
        }
        let title = call.child_by_field_name("arguments").and_then(|arguments| arguments.named_child(0));
        callee.is_some_and(|callee| TEST_CALLBACK.is_match(self.text(callee)))
            || title.is_some_and(|title| {
                matches!(title.kind(), "string" | "template_string") && self.text(title).contains(' ')
            })
    }

    /// A `for` that stops on a condition other than its counter.
    fn script_poll(&self, node: Node<'_>) -> bool {
        exits_early(node) || self.field(node, "condition").contains(['&', '|', '(', '!'])
    }

    /// Whether the nearest function is a test callback or a named helper, and
    /// not a mock or handler whose delay is the behavior it simulates.
    fn runs_in_test(&self, node: Node<'_>, timer: bool) -> bool {
        let mut node = node;
        while let Some(parent) = node.parent() {
            match parent.kind() {
                "ERROR" => return false,
                "while_statement" | "do_statement" if timer => return false,
                "for_statement" | "for_in_statement" if timer && self.script_poll(parent) => return false,
                "function_declaration" => return !timer || !returns_value(parent),
                "method_definition" => return parent.parent().is_some_and(|body| body.kind() == "class_body"),
                "arrow_function" | "function_expression" => {
                    let Some(owner) = parent.parent() else { return false };
                    return match owner.kind() {
                        "variable_declarator" => !timer || !returns_value(parent),
                        "arguments" => owner
                            .parent()
                            .is_some_and(|call| self.registers_test(call)),
                        _ => false,
                    };
                }
                _ => node = parent,
            }
        }
        true
    }
}

#[cfg(test)]
#[path = "test_smells_tests.rs"]
mod tests;
