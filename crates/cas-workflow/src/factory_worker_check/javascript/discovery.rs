//! Source parsing, changed-test selection and static test identities.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::Value;
use tree_sitter::{Node, Parser};

use crate::bounded_process::Command;

use super::super::{self as worker_check, stability::Identity};
use super::{ParseError, javascript, runner_config_file, runner_hint, safe_path, test_file, test_match};

/// Only hunks intersecting a test function (or its suite title) select it.
/// `base` is the scoped proof base and only the delivered `head` is parsed:
/// intermediate commits never count. `owned`, when known, keeps only head
/// lines blamed on the task's own commits. A base revision that does not
/// parse has no prior tests to compare. Dynamic titles fail closed.
pub(crate) fn changed_tests(
    repo: &Path,
    base: &str,
    head: &str,
    paths: &[String],
    owned: Option<&BTreeSet<String>>,
) -> Result<Vec<Identity>> {
    select_changed_tests(repo, base, head, paths, owned, None)
}

pub(super) fn select_changed_tests(
    repo: &Path,
    base: &str,
    head: &str,
    paths: &[String],
    owned: Option<&BTreeSet<String>>,
    mut fixture_hint: Option<&mut dyn FnMut(&str, usize)>,
) -> Result<Vec<Identity>> {
    let mut selected = BTreeSet::new();
    for path in paths.iter().filter(|path| javascript(path)) {
        if !safe_path(path) {
            bail!("invalid JavaScript stability path: {path}");
        }
        if worker_check::git(repo, &["ls-tree", "--name-only", head, "--", path])?.is_empty() || runner_config_file(path)
            || Path::new(path).file_stem().and_then(|stem| stem.to_str()).is_some_and(|stem| stem.ends_with(".d"))
        {
            continue;
        }
        let diff = worker_check::git(
            repo,
            &[
                "diff",
                "--no-ext-diff",
                "--no-color",
                "--unified=0",
                base,
                head,
                "--",
                path,
            ],
        )?;
        let mut lines = changed_lines(&diff)?;
        if let Some(owned) = owned {
            let authored = authored_lines(repo, base, head, path, owned)?;
            lines = lines
                .into_iter()
                .flat_map(|(start, end)| {
                    if start > end {
                        // A pure deletion has no surviving line to blame.
                        return vec![(start, end)];
                    }
                    (start..=end)
                        .filter(|line| authored.contains(line))
                        .map(|line| (line, line))
                        .collect()
                })
                .collect();
        }
        let source = String::from_utf8(show(repo, head, path)?.context(format!("cannot read {head}:{path}"))?)?;
        let old = show(repo, base, path)?
            .map(String::from_utf8)
            .transpose()?
            .unwrap_or_default();
        // GH #2221: tests generated from a changed or newly selected JSON
        // catalogue have no changed test line, so only a whole-spec run proves them.
        if let Some(data) = changed_data_import(repo, base, head, path, &source, &old)? {
            bail!("{path} generates tests from {data}, which the delivery changed or newly selected; a static selection would omit them");
        }
        // A restored file has no delivered test change. Do not require
        // runtime identities for callbacks merely present in its final tree.
        if lines.is_empty() {
            continue;
        }
        // Vue's template/SFC grammar is not JavaScript test registration.
        // Its runner owns dependency discovery, including the Vue transform.
        if path.ends_with(".vue") {
            bail!("Vue component {path} requires related-test proof");
        }
        let test_file = super::test_file(path);
        let tree = source_tree(path, &source)?;
        let root = tree.root_node();
        if let Some(report) = fixture_hint.as_deref_mut()
            && test_file && matches!(Path::new(path).extension().and_then(|ext| ext.to_str()), Some("ts" | "tsx" | "mts" | "cts"))
        {
            let mut sites = BTreeSet::new();
            fixture_hint_lines(root, &source, &lines, &mut sites);
            for line in sites {
                report(path, line);
            }
        }
        let all = tests_from_tree(root, path, &source, &[(1, usize::MAX)], false)?;
        let only_deletions = lines.iter().all(|(start, end)| start > end);
        if test_file && all.is_empty() && !source.trim().is_empty() && !only_deletions {
            bail!(
                "cannot resolve tests in {path}: test factories require explicit source-to-runtime identities"
            );
        }
        // The unchanged base can hold a construct the parser cannot read; only
        // the delivered tip must parse (cas-6aa9). No base inventory means
        // every changed test is new.
        let previous: BTreeMap<_, _> = parsed_tests(path, &old, &[(1, usize::MAX)], false)
            .unwrap_or_default()
            .into_iter()
            .map(|(identity, body, _)| (identity, body))
            .collect();
        for (identity, body, _) in tests_from_tree(root, path, &source, &lines, true)? {
            // Hunk lines may contain several calls. Repeating an unchanged
            // neighbour would violate the delivery-only selection contract.
            if previous.get(&identity) != Some(&body) {
                selected.insert(identity);
            }
        }
    }
    Ok(selected.into_iter().collect())
}

fn fixture_hint_lines(node: Node<'_>, source: &str, lines: &[(usize, usize)], sites: &mut BTreeSet<usize>) {
    if !overlaps(node, lines) {
        return;
    }
    let hint = if node.kind() == "as_expression"
        && let (Some(value), Some(assertion)) = (node.named_child(0), node.named_child(1))
    {
        text(assertion, source) == "never" || bare_fixture_literal(value)
    } else if node.kind() == "call_expression"
        && let Some(method) = node.child_by_field_name("function")
        && let Some(property) = method.child_by_field_name("property")
        && matches!(text(property, source), "mockReturnValue" | "mockResolvedValue" | "mockReturnValueOnce" | "mockResolvedValueOnce")
        && let Some(mock) = method.child_by_field_name("object")
        && mock.kind() == "call_expression"
        && mock.child_by_field_name("function").is_some_and(|name| matches!(text(name, source), "vi.fn" | "jest.fn"))
        && mock.child_by_field_name("type_arguments").is_none()
        && mock.child_by_field_name("arguments").is_some_and(|args| args.named_child_count() == 0)
        && let Some(value) = node.child_by_field_name("arguments").and_then(|args| args.named_child(0))
    {
        overlaps(value, lines) && bare_fixture_literal(value)
    } else {
        false
    };
    if hint {
        sites.insert(node.start_position().row + 1);
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        fixture_hint_lines(child, source, lines, sites);
    }
}

fn bare_fixture_literal(mut value: Node<'_>) -> bool {
    while matches!(value.kind(), "parenthesized_expression" | "as_expression")
        && let Some(inner) = value.named_child(0)
    {
        value = inner;
    }
    matches!(value.kind(), "object" | "array")
}

fn changed_data_import(repo: &Path, base: &str, head: &str, path: &str, source: &str, old: &str) -> Result<Option<String>> {
    let imported = registering_json_imports(path, source)?;
    if let Some(switched) = imported.symmetric_difference(&registering_json_imports(path, old)?).next() {
        return Ok(Some(switched.clone()));
    }
    let changed = worker_check::git(repo, &["diff", "--name-only", base, head, "--", "*.json"])?;
    for data in changed.lines().filter(|data| imported.contains(*data)) {
        if !catalogue_versions(repo, base, head, data)?.is_some_and(|versions|
            unchanged_catalogue_reads(path, source, data, &versions)
                && (old == source || unchanged_catalogue_reads(path, old, data, &versions)))
        {
            return Ok(Some(data.to_owned()));
        }
    }
    Ok(None)
}

fn catalogue_versions(repo: &Path, base: &str, head: &str, data: &str) -> Result<Option<(Value, Value)>> {
    if base == head { return Ok(None); }
    let object = |revision| -> Result<Option<Value>> {
        Ok(show(repo, revision, data)?.and_then(|bytes| serde_json::from_slice(&bytes).ok()).filter(Value::is_object))
    };
    Ok(object(base)?.zip(object(head)?))
}

fn unchanged_catalogue_reads(path: &str, source: &str, data: &str, versions: &(Value, Value)) -> bool {
    literal_catalogue_reads(path, source, data).is_some_and(|reads| reads.iter().all(|keys| {
        let leaves = keys.iter().try_fold((&versions.0, &versions.1), |(before, after), key| {
            Some((before.as_object()?.get(key)?, after.as_object()?.get(key)?))
        });
        matches!(leaves, Some((Value::String(before), Value::String(after))) if before == after)
    }))
}

fn literal_catalogue_reads(path: &str, source: &str, data: &str) -> Option<Vec<Vec<String>>> {
    let tree = source_tree(path, source).ok()?;
    let root = tree.root_node();
    let directory = Path::new(path).parent()?;
    let names_catalogue = |literal| title(literal, source)
        .filter(|from| from.starts_with("./") || from.starts_with("../"))
        .is_some_and(|from| normalize_relative(directory, &from) == Path::new(data));
    let mut cursor = root.walk();
    let import = root.named_children(&mut cursor).find(|node| node.kind() == "import_statement"
        && node.child_by_field_name("source").is_some_and(names_catalogue))?;
    let from = import.child_by_field_name("source")?;
    let mut cursor = import.walk();
    let clause = import.named_children(&mut cursor).find(|node| node.kind() == "import_clause")?;
    let binding = clause.named_child(0).filter(|node| node.kind() == "identifier" && clause.named_child_count() == 1)?;
    let name = text(binding, source);
    let mut stack = vec![root];
    let mut reads = Vec::new();
    while let Some(node) = stack.pop() {
        if node != from && matches!(node.kind(), "string" | "template_string")
            && (names_catalogue(node) || text(node, source).get(1..).is_some_and(|raw| raw.starts_with('.') && raw.contains('\\')))
        {
            return None;
        }
        if node != binding && matches!(node.kind(), "identifier" | "shorthand_property_identifier" | "shorthand_property_identifier_pattern") {
            let identifier = text(node, source);
            if identifier.contains('\\') || identifier == "eval" { return None; }
            if identifier == name {
                if node.kind() != "identifier" { return None; }
                reads.push(literal_catalogue_read(node, source)?);
            }
        }
        let mut cursor = node.walk();
        stack.extend(node.named_children(&mut cursor));
    }
    (!reads.is_empty()).then_some(reads)
}

fn literal_catalogue_read(mut expression: Node<'_>, source: &str) -> Option<Vec<String>> {
    let mut keys = Vec::new();
    while let Some(parent) = expression.parent() {
        if parent.child_by_field_name("object") != Some(expression) { break; }
        let key = match parent.kind() {
            "member_expression" => text(parent.child_by_field_name("property")?, source).to_owned(),
            "subscript_expression" => title(parent.child_by_field_name("index").filter(|index| index.kind() == "string")?, source)?,
            _ => return None,
        };
        if key == "__proto__" || key.contains('\\') { return None; }
        keys.push(key);
        expression = parent;
    }
    let parent = expression.parent()?;
    let read = match parent.kind() {
        "arguments" | "template_substitution" => true,
        "pair" | "variable_declarator" => parent.child_by_field_name("value") == Some(expression),
        _ => false,
    };
    (read && !keys.is_empty()).then_some(keys)
}

/// Repository paths of the JSON files a source imports by relative literal.
fn json_imports(path: &str, source: &str) -> Result<BTreeSet<String>> {
    Ok(relative_literals(path, source)?.into_iter()
        .filter(|resolved| resolved.extension().is_some_and(|extension| extension == "json"))
        .filter_map(|resolved| resolved.to_str().map(str::to_owned))
        .collect())
}

fn registering_json_imports(path: &str, source: &str) -> Result<BTreeSet<String>> {
    if !test_file(path) { return Ok(BTreeSet::new()); }
    let imported = json_imports(path, source)?;
    if imported.is_empty() { return Ok(imported); }
    let Ok(tree) = source_tree(path, source) else { return Ok(imported) };
    const FUNCTIONS: [&str; 5] = ["arrow_function", "function_expression", "function_declaration", "generator_function_declaration", "method_definition"];
    fn references(node: Node<'_>, source: &str, into_functions: bool, found: &mut Vec<String>) {
        if matches!(node.kind(), "identifier" | "shorthand_property_identifier") { found.push(text(node, source).to_owned()); }
        if !into_functions && FUNCTIONS.contains(&node.kind()) { return; }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) { references(child, source, into_functions, found); }
    }
    let refs = |node: Node<'_>, into_functions: bool| { let mut found = Vec::new(); references(node, source, into_functions, &mut found); found };
    let directory = Path::new(path).parent().unwrap_or(Path::new(""));
    let mut bound: BTreeMap<String, String> = BTreeMap::new();
    let mut declarators = Vec::new();
    let mut calls = Vec::new();
    let mut controls = Vec::new();
    let mut aliases = BTreeMap::new();
    imported_aliases(tree.root_node(), source, &mut aliases);
    let mut stack = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "import_statement" => if let Some(from) = node.child_by_field_name("source")
                && let Some(data) = title(from, source).map(|literal| normalize_relative(directory, &literal))
                    .and_then(|data| data.to_str().map(str::to_owned)).filter(|data| imported.contains(data))
            {
                let mut cursor = node.walk();
                for clause in node.named_children(&mut cursor).filter(|child| child.kind() == "import_clause") {
                    for name in refs(clause, false) { bound.insert(name, data.clone()); }
                }
            },
            "variable_declarator" => declarators.push(node),
            "call_expression" => calls.push(node),
            "for_statement" | "for_in_statement" | "while_statement" | "if_statement" | "switch_statement" => controls.push(node),
            _ => {}
        }
        let mut cursor = node.walk();
        stack.extend(node.named_children(&mut cursor));
    }
    let callee_root = |call: Node<'_>| call.child_by_field_name("function").and_then(|function| refs(function, false).into_iter().next());
    let suite_or_test = |call: Node<'_>| declaration(call, source, &aliases).map(|(suite, ..)| suite)
        .or_else(|| callee_root(call).filter(|root| aliases.contains_key(root)).map(|_| false));
    fn callback_of(function: Node<'_>) -> Option<Node<'_>> {
        function.parent().filter(|parent| parent.kind() == "arguments").and_then(|arguments| arguments.parent())
    }
    let local_name = |function: Node<'_>| match function.kind() {
        "function_declaration" | "generator_function_declaration" => function.child_by_field_name("name"),
        "arrow_function" | "function_expression" => function.parent().filter(|parent| parent.kind() == "variable_declarator")
            .and_then(|declarator| declarator.child_by_field_name("name")),
        _ => None,
    }.map(|name| text(name, source).to_owned());
    let deferred = |node: Node<'_>, eager: &BTreeSet<String>| {
        let mut scope = node.parent();
        while let Some(current) = scope {
            if FUNCTIONS.contains(&current.kind()) {
                match callback_of(current) {
                    Some(call) if suite_or_test(call) == Some(false) || call.child_by_field_name("function").is_some_and(|function|
                        matches!(text(function, source).rsplit('.').next(), Some("beforeEach" | "afterEach" | "beforeAll" | "afterAll"))) => return true,
                    Some(_) => {}
                    None if local_name(current).is_some_and(|name| eager.contains(&name))
                        || current.parent().filter(|parent| parent.kind() == "parenthesized_expression")
                            .and_then(|parent| parent.parent()).is_some_and(|call| call.kind() == "call_expression") => {}
                    None => return true,
                }
            }
            scope = current.parent();
        }
        false
    };
    let mut eager = BTreeSet::new();
    loop {
        let found: BTreeSet<String> = calls.iter().copied().filter(|call| !deferred(*call, &eager)).filter_map(callee_root).collect();
        if found.is_subset(&eager) { break; }
        eager.extend(found);
    }
    loop {
        let before = bound.len();
        for declarator in declarators.iter().copied().filter(|declarator| !deferred(*declarator, &eager)) {
            let (Some(name), Some(value)) = (declarator.child_by_field_name("name"), declarator.child_by_field_name("value")) else { continue };
            let data = refs(value, true).into_iter().find_map(|word| bound.get(&word).cloned()).or_else(|| {
                relative_literals(path, text(value, source)).ok()?.into_iter()
                    .filter_map(|resolved| resolved.to_str().map(str::to_owned)).find(|data| imported.contains(data))
            });
            if let Some(data) = data {
                for word in refs(name, false) { bound.entry(word).or_insert_with(|| data.clone()); }
            }
        }
        if bound.len() == before { break; }
    }
    let mut registering = BTreeSet::new();
    for call in calls.iter().copied().filter(|call| !deferred(*call, &eager)) {
        let mut used = call.child_by_field_name("function").map(|function| refs(function, false)).unwrap_or_default();
        let mut cursor = call.walk();
        for argument in call.child_by_field_name("arguments").into_iter().flat_map(|arguments| arguments.named_children(&mut cursor).collect::<Vec<_>>()) {
            used.extend(refs(argument, false));
        }
        registering.extend(used.into_iter().filter_map(|word| bound.get(&word).cloned()));
    }
    for control in controls.into_iter().filter(|control| !deferred(*control, &eager)) {
        let body = ["body", "consequence", "alternative"].map(|field| control.child_by_field_name(field));
        let mut cursor = control.walk();
        for part in control.named_children(&mut cursor).filter(|child| !body.contains(&Some(*child))) {
            registering.extend(refs(part, false).into_iter().filter_map(|word| bound.get(&word).cloned()));
        }
    }
    Ok(registering)
}

fn normalize_relative(directory: &Path, literal: &str) -> PathBuf {
    let mut resolved = PathBuf::new();
    for part in directory.join(literal).components() {
        match part {
            Component::ParentDir => { resolved.pop(); }
            Component::CurDir => {}
            other => resolved.push(other),
        }
    }
    resolved
}

pub(in crate::factory_worker_check) fn reads_committed_hub_bundle(path: &str, source: &str) -> Result<bool> {
    let tree = source_tree(path, source)?;
    let directory = Path::new(path).parent().unwrap_or(Path::new(""));
    let working_dirs = [Path::new(""), Path::new("hub-web"), directory];
    let is_bundle = |base, value: &str| normalize_relative(base, value).starts_with("hub-web/dist");
    let mut pending = vec![tree.root_node()];
    while let Some(node) = pending.pop() {
        if matches!(node.kind(), "import_statement" | "export_statement")
            && node.child_by_field_name("source").and_then(|literal| title(literal, source))
                .is_some_and(|value| is_bundle(directory, &value))
        {
            return Ok(true);
        }
        if let Some(callee) = match node.kind() {
            "call_expression" => node.child_by_field_name("function"),
            "new_expression" => node.child_by_field_name("constructor"),
            _ => None,
        } && let Some(arguments) = node.child_by_field_name("arguments") {
            let name = text(callee.child_by_field_name("property").unwrap_or(callee), source);
            let mut cursor = arguments.walk();
            let mut args = arguments.named_children(&mut cursor).filter(|arg| arg.kind() != "comment");
            if let Some(first) = args.next() {
                let reads_bundle = match name {
                    "join" | "resolve" if matches!(text(callee, source), "join" | "resolve" | "path.join" | "path.resolve") => {
                        let from_source = text(first, source) == "__dirname";
                        let static_prefix = (!from_source).then_some(first).into_iter().chain(args)
                            .map_while(|arg| title(arg, source)).collect::<Vec<_>>().join("/");
                        let bases = if from_source { std::slice::from_ref(&directory) } else { &working_dirs };
                        bases.iter().any(|base| is_bundle(base, &static_prefix))
                    }
                    "URL" | "require" | "import" => path_literal(first, source, &|value| is_bundle(directory, value)),
                    "readFile" | "readFileSync" | "readdir" | "readdirSync" | "open" | "openSync"
                    | "stat" | "statSync" | "createReadStream" | "access" | "accessSync" | "existsSync" => {
                        path_literal(first, source, &|value| working_dirs.iter().any(|base| is_bundle(base, value)))
                    }
                    _ => false,
                };
                if reads_bundle { return Ok(true); }
            }
        }
        let mut cursor = node.walk();
        pending.extend(node.named_children(&mut cursor));
    }
    Ok(false)
}

fn path_literal(node: Node<'_>, source: &str, matches: &impl Fn(&str) -> bool) -> bool {
    if let Some(value) = title(node, source) { return matches(&value); }
    if node.kind() == "template_string" {
        return node.named_child(0).is_some_and(|prefix| prefix.kind() == "string_fragment" && matches(text(prefix, source)));
    }
    if matches!(node.kind(), "binary_expression" | "ternary_expression" | "parenthesized_expression") {
        let mut cursor = node.walk();
        return node.named_children(&mut cursor).any(|child| path_literal(child, source, matches));
    }
    false
}

/// Repository paths that a source's relative string literals name, resolved
/// from the source's own directory (`'./scenarios.json'`, `'../prisma/migrations'`).
fn relative_literals(path: &str, source: &str) -> Result<Vec<PathBuf>> {
    let directory = Path::new(path).parent().unwrap_or(Path::new(""));
    let literal = regex::Regex::new(r#"["'`](\.{1,2}/[^"'`\s$]+)["'`]"#)?;
    Ok(literal.captures_iter(source).map(|capture| normalize_relative(directory, &capture[1])).collect())
}

pub(crate) fn catalogue_specs(repo: &Path, base: Option<&str>, head: &str, data: &str) -> Result<Vec<String>> {
    let Some(name) = Path::new(data).file_name().and_then(|name| name.to_str()) else { return Ok(Vec::new()) };
    let output = Command::new("git").env("GIT_OPTIONAL_LOCKS", "0").current_dir(repo)
        .args(["grep", "-l", "-F", "-e", name, head]).output()?;
    if !matches!(output.status.code(), Some(0 | 1)) {
        bail!("git grep {name} {head} failed");
    }
    let versions = base.map(|base| catalogue_versions(repo, base, head, data)).transpose()?.flatten();
    let prefix = format!("{head}:");
    let mut specs = Vec::new();
    for spec in String::from_utf8(output.stdout)?.lines().filter_map(|line| line.strip_prefix(&prefix)) {
        if !javascript(spec) || !test_match(spec, runner_hint(repo, spec)) {
            continue;
        }
        let bytes = show(repo, head, spec)?.unwrap_or_default();
        let source = String::from_utf8_lossy(&bytes);
        if !registering_json_imports(spec, &source)?.contains(data) { continue; }
        if let (Some(base), Some(versions), Ok(source)) = (base, &versions, std::str::from_utf8(&bytes))
            && unchanged_catalogue_reads(spec, source, data, versions)
            && let Some(old) = show(repo, base, spec)?.and_then(|bytes| String::from_utf8(bytes).ok())
            && (old == source || unchanged_catalogue_reads(spec, &old, data, versions))
        {
            continue;
        }
        specs.push(spec.to_owned());
    }
    Ok(specs)
}

/// GH #2224, #2266: for each changed `input` under `package`, the test files
/// at `head` that read it through a relative literal: the input itself (a JSON
/// catalogue), a module import without its extension (a fixture), or a
/// directory holding it inside the package (Prisma migrations). An input read
/// any other way has no covering spec here and maps to an empty list.
pub(in crate::factory_worker_check) fn covering_specs(repo: &Path, head: &str, package: &str, inputs: &[&str]) -> Result<BTreeMap<String, Vec<String>>> {
    let listed = worker_check::git(repo, &["ls-tree", "-r", "--name-only", head, "--", if package.is_empty() { "." } else { package }])?;
    let mut covering: BTreeMap<String, Vec<String>> = inputs.iter().map(|input| ((*input).to_owned(), Vec::new())).collect();
    for spec in listed.lines().filter(|path| javascript(path) && test_match(path, runner_hint(repo, path))) {
        let source = String::from_utf8_lossy(&show(repo, head, spec)?.unwrap_or_default()).into_owned();
        let literals = relative_literals(spec, &source)?;
        for input in inputs {
            let input_path = Path::new(input);
            let reads = |resolved: &Path| {
                let inside = resolved.starts_with(package) && resolved != Path::new(package) && !Path::new(spec).starts_with(resolved);
                resolved == input_path
                    || (javascript(input) && (input_path.with_extension("") == resolved
                        || input_path.parent() == Some(resolved) && input_path.file_stem().is_some_and(|stem| stem == "index")))
                    || (inside && input_path.starts_with(resolved))
            };
            if literals.iter().any(|resolved| reads(resolved)) {
                covering.entry((*input).to_owned()).or_default().push(spec.to_owned());
            }
        }
    }
    Ok(covering)
}

fn show(repo: &Path, revision: &str, path: &str) -> Result<Option<Vec<u8>>> {
    let output = Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .current_dir(repo)
        .args(["show", &format!("{revision}:{path}")])
        .output()?;
    Ok(output.status.success().then_some(output.stdout))
}

/// Head lines whose blame, bounded at the proof base, is a task commit.
fn authored_lines(
    repo: &Path,
    base: &str,
    head: &str,
    path: &str,
    owned: &BTreeSet<String>,
) -> Result<BTreeSet<usize>> {
    let blame = worker_check::git(
        repo,
        &["blame", "--porcelain", &format!("{base}..{head}"), "--", path],
    )?;
    let mut lines = BTreeSet::new();
    for header in blame.lines().filter(|line| !line.starts_with('\t')) {
        let mut fields = header.split(' ');
        if let (Some(commit), Some(_), Some(line)) = (fields.next(), fields.next(), fields.next())
            && commit.len() >= 40
            && commit.bytes().all(|byte| byte.is_ascii_hexdigit())
            && owned.contains(commit)
        {
            lines.insert(line.parse()?);
        }
    }
    Ok(lines)
}

pub(super) fn changed_lines(diff: &str) -> Result<Vec<(usize, usize)>> {
    diff.lines()
        .filter(|line| line.starts_with("@@ "))
        .map(|line| {
            let range = line
                .split_whitespace()
                .nth(2)
                .context("git hunk new range")?
                .strip_prefix('+')
                .context("git hunk new range prefix")?;
            let (start, count) = range.split_once(',').unwrap_or((range, "1"));
            let start: usize = start.parse()?;
            let count: usize = count.parse()?;
            // A deletion is a gap after `start`, not a surviving changed line.
            // Reversed bounds intersect a containing scope but neither neighbour.
            Ok(if count == 0 { (start + 1, start) } else { (start, start + count - 1) })
        })
        .collect()
}

fn overlaps(node: Node<'_>, lines: &[(usize, usize)]) -> bool {
    lines.iter().any(|(start, end)| {
        *start <= node.end_position().row + 1 && *end >= node.start_position().row + 1
    })
}

pub(super) fn text<'a>(node: Node<'_>, source: &'a str) -> &'a str {
    node.utf8_text(source.as_bytes()).unwrap_or_default()
}

/// Decode static strings only. Unsupported JavaScript escapes fail closed.
pub(super) fn title(node: Node<'_>, source: &str) -> Option<String> {
    if !matches!(node.kind(), "string" | "template_string") {
        return None;
    }
    let raw = text(node, source);
    let contents = raw.get(1..raw.len().checked_sub(1)?)?;
    if raw.starts_with('"')
        && let Ok(decoded) = serde_json::from_str(raw)
    {
        return Some(decoded);
    }
    if raw.starts_with('`') && contents.contains("${") {
        return None;
    }
    unescape(contents)
}

/// Simple single-character JavaScript escapes (GH #2093: `'it\'s'`); anything
/// else, such as `\u0041` or a line continuation, is not a static identity.
fn unescape(contents: &str) -> Option<String> {
    let mut decoded = String::with_capacity(contents.len());
    let mut chars = contents.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            decoded.push(ch);
            continue;
        }
        decoded.push(match chars.next()? {
            escaped @ ('\'' | '"' | '`' | '\\' | '/' | '$') => escaped,
            'n' => '\n',
            't' => '\t',
            'r' => '\r',
            _ => return None,
        });
    }
    Some(decoded)
}

/// GH #2112: a suite title built at runtime (`describe(api, …)`, a template
/// with `${…}`) names a family of suites. Literal parts are kept and each
/// dynamic part becomes a `%s` placeholder of the parameterized identity.
/// `None` for a static title.
fn dynamic_suite_title(node: Option<Node<'_>>, source: &str) -> Option<String> {
    let Some(node) = node else { return Some("%s".into()) };
    if title(node, source).is_some() {
        return None;
    }
    if node.kind() != "template_string" {
        return Some("%s".into());
    }
    let mut cursor = node.walk();
    let mut pattern = String::new();
    for part in node.children(&mut cursor) {
        match part.kind() {
            "string_fragment" | "string_content" => pattern.push_str(&unescape(text(part, source))?),
            "template_substitution" => pattern.push_str("%s"),
            "escape_sequence" => pattern.push_str(&unescape(text(part, source))?),
            _ => {}
        }
    }
    Some(pattern)
}

/// `(suite, supported, parameterized)` for a test registration call.
/// `it.each(table)(title, fn)` and its tagged-template form register one
/// runtime test per row; their title is a placeholder template.
fn declaration(
    node: Node<'_>,
    source: &str,
    aliases: &BTreeMap<String, String>,
) -> Option<(bool, bool, bool)> {
    let mut function = node.child_by_field_name("function")?;
    let mut parameterized = false;
    if function.kind() == "call_expression"
        && let Some(inner) = function.child_by_field_name("function")
        && inner.kind() == "member_expression"
        && text(inner, source).ends_with(".each")
    {
        function = inner;
        parameterized = true;
    }
    let (suite, supported) = callee(function, source, aliases, parameterized)?;
    Some((suite, supported, parameterized))
}

/// cas-6a3c: `(cond ? describe : describe.skip)(…)` declares a suite when both
/// branches declare the same kind; jest names its tests with that title.
fn callee(function: Node<'_>, source: &str, aliases: &BTreeMap<String, String>, parameterized: bool) -> Option<(bool, bool)> {
    match function.kind() {
        "call_expression" => {
            let inner = function.child_by_field_name("function")?;
            let property = inner.child_by_field_name("property")?;
            matches!(text(property, source), "skipIf" | "runIf")
                .then(|| callee(inner, source, aliases, parameterized)).flatten()
        }
        "parenthesized_expression" => callee(function.named_child(0)?, source, aliases, parameterized),
        "ternary_expression" => {
            let (suite, supported) = callee(function.child_by_field_name("consequence")?, source, aliases, parameterized)?;
            let (other, also) = callee(function.child_by_field_name("alternative")?, source, aliases, parameterized)?;
            (suite == other).then_some((suite, supported && also))
        }
        _ => {
            let name = text(function, source);
            named_declaration(if parameterized { name.strip_suffix(".each")? } else { name }, aliases)
        }
    }
}

/// A conditional callee that names the test API yet resolves to no single kind.
fn unresolved_callee(function: Node<'_>, source: &str, aliases: &BTreeMap<String, String>) -> bool {
    let mut root = function;
    while let Some(inner) = match root.kind() {
        "member_expression" => root.child_by_field_name("object"),
        "call_expression" => root.child_by_field_name("function"),
        _ => None,
    } { root = inner; }
    (matches!(function.kind(), "parenthesized_expression" | "ternary_expression")
        || (root.kind() == "identifier" && aliases.get(text(root, source)).is_some_and(|api| api == UNRESOLVED_API)))
        && callee(function, source, aliases, false).is_none()
        && names_test_api(function, source, aliases)
}

fn names_test_api(node: Node<'_>, source: &str, aliases: &BTreeMap<String, String>) -> bool {
    match node.kind() {
        "identifier" => matches!(text(node, source), "test" | "it" | "describe") || aliases.contains_key(text(node, source)),
        "member_expression" => node.child_by_field_name("object").is_some_and(|object| names_test_api(object, source, aliases)),
        "call_expression" => node.child_by_field_name("function").is_some_and(|function| names_test_api(function, source, aliases)),
        "parenthesized_expression" => node.named_child(0).is_some_and(|inner| names_test_api(inner, source, aliases)),
        "ternary_expression" => ["consequence", "alternative"].iter()
            .any(|field| node.child_by_field_name(field).is_some_and(|branch| names_test_api(branch, source, aliases))),
        _ => false,
    }
}

fn named_declaration(name: &str, aliases: &BTreeMap<String, String>) -> Option<(bool, bool)> {
    let parts: Vec<_> = name.split('.').collect();
    let raw_root = name
        .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
        .next()?;
    let root = aliases
        .get(raw_root)
        .map(|api| api.trim_start_matches(GATED_API))
        .unwrap_or(raw_root);
    if !matches!(root, "test" | "it" | "describe") {
        return None;
    }
    let suite = root == "describe" || parts.get(1) == Some(&"describe");
    let offset = if root == "test" && suite { 2 } else { 1 };
    if parts[0] == raw_root
        && parts[offset..].iter().all(|part| {
            matches!(
                *part,
                "only"
                    | "skip"
                    | "todo"
                    | "concurrent"
                    | "sequential"
                    | "serial"
                    | "parallel"
                    | "fails"
                    | "fail"
                    | "fixme"
                    | "skipIf"
                    | "runIf"
            )
        })
    {
        Some((suite, true))
    } else if parts.last().is_some_and(|part| {
        matches!(
            *part,
            "configure"
                | "use"
                | "extend"
                | "info"
                | "setTimeout"
                | "step"
                | "slow"
                | "beforeAll"
                | "afterAll"
                | "beforeEach"
                | "afterEach"
        )
    }) {
        None
    } else {
        Some((suite, false))
    }
}

#[cfg(test)]
pub(super) fn source_tests(path: &str, source: &str, lines: &[(usize, usize)]) -> Result<Vec<Identity>> {
    Ok(parsed_tests(path, source, lines, true)?
        .into_iter()
        .map(|(identity, ..)| identity)
        .collect())
}

/// The runtime test names an `it.each` test expands to, with how many rows
/// share each name.
pub(super) type Expansion = BTreeMap<String, usize>;

/// The names each changed `it.each` test expands to under Vitest, read from its
/// literal table in the source, independent of any run (cas-c1df). A test whose
/// table or title cannot be expanded exactly, or that sits under a templated
/// suite, has no entry.
pub(super) fn source_rows(path: &str, source: &str) -> Result<BTreeMap<Identity, Expansion>> {
    Ok(parsed_tests(path, source, &[(1, usize::MAX)], false)?
        .into_iter()
        .filter_map(|(identity, _, rows)| Some((identity, rows?)))
        .collect())
}

fn parsed_tests(
    path: &str,
    source: &str,
    lines: &[(usize, usize)],
    strict: bool,
) -> Result<Vec<(Identity, String, Option<Expansion>)>> {
    let tree = source_tree(path, source)?;
    tests_from_tree(tree.root_node(), path, source, lines, strict)
}

fn tests_from_tree(
    root: Node<'_>,
    path: &str,
    source: &str,
    lines: &[(usize, usize)],
    strict: bool,
) -> Result<Vec<(Identity, String, Option<Expansion>)>> {
    let mut aliases = BTreeMap::new();
    imported_aliases(root, source, &mut aliases);
    if strict {
        reject_retry_configuration(root, source, path, &aliases, false)?;
    }
    let mut tests = Vec::new();
    walk(
        root,
        source,
        path,
        lines,
        &[],
        false,
        false,
        false,
        false,
        strict,
        &aliases,
        &mut tests,
    )?;
    let mut unique = BTreeSet::new();
    if tests.iter().any(|(identity, ..)| !unique.insert(identity)) {
        bail!("ambiguous source-to-runtime test identity in {path}");
    }
    Ok(tests)
}

#[derive(Debug)]
pub(super) struct DeclaredSite {
    pub(super) line: usize,
    pub(super) column: usize,
    pub(super) names: Vec<String>,
}

pub(super) fn source_tree(path: &str, source: &str) -> Result<tree_sitter::Tree> {
    let mut parser = Parser::new();
    let language = if path.ends_with("tsx") || path.ends_with("jsx") {
        tree_sitter_typescript::LANGUAGE_TSX
    } else {
        tree_sitter_typescript::LANGUAGE_TYPESCRIPT
    };
    parser.set_language(&language.into())?;
    let tree = parser
        .parse(mask_type_imports(source).as_ref(), None)
        .with_context(|| format!("JavaScript test parse of {path}"))?;
    if let Some(node) = first_parse_error(tree.root_node()) {
        let at = node.start_position();
        return Err(ParseError {
            path: path.to_string(),
            line: at.row + 1,
            column: at.column + 1,
            missing: node.is_missing(),
            near: source
                .get(node.start_byte()..node.end_byte())
                .unwrap_or_default()
                .split('\n')
                .next()
                .unwrap_or_default()
                .chars()
                .take(40)
                .collect(),
        }
        .into());
    }
    Ok(tree)
}

/// The outermost unparsed or missing node, in source order.
fn first_parse_error(node: Node<'_>) -> Option<Node<'_>> {
    if node.is_error() || node.is_missing() {
        return Some(node);
    }
    if !node.has_error() {
        return None;
    }
    let mut cursor = node.walk();
    node.children(&mut cursor).find_map(first_parse_error)
}

/// cas-6aa9: tree-sitter-typescript 0.23.2, the newest release, cannot parse
/// two valid type-argument forms: `import(…)` as a call's type argument
/// (`f<typeof import('m')>()`, pulse-card auth.test.ts:28) and type arguments
/// on a tagged template (`prisma.$queryRaw<Row[]>`…``, GH #2054). Blank the
/// first to an identifier and the second to spaces of the same byte length,
/// so every offset, line and test title is unchanged.
fn mask_type_imports(source: &str) -> std::borrow::Cow<'_, str> {
    static TYPE_IMPORT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"<\s*(?:typeof\s+)?(import\s*\(\s*(?:'[^'\n]*'|"[^"\n]*")\s*\))"#).unwrap()
    });
    static TEMPLATE_TYPE_ARGUMENTS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"[\w$](<[^<>`;=()\n]*(?:<[^<>`;=()\n]*>[^<>`;=()\n]*)*>)\s*`").unwrap()
    });
    let imports = TYPE_IMPORT.replace_all(source, |caps: &regex::Captures<'_>| {
        let (whole, query) = (&caps[0], caps.get(1).unwrap());
        let start = query.start() - caps.get(0).unwrap().start();
        let masked = query.as_str().bytes().enumerate().map(|(index, byte)|
            if matches!(byte, b'\n' | b'\r') { byte as char } else if index == 0 { '_' } else { ' ' }).collect::<String>();
        format!("{}{}", &whole[..start], masked)
    });
    if !TEMPLATE_TYPE_ARGUMENTS.is_match(&imports) {
        return imports;
    }
    std::borrow::Cow::Owned(TEMPLATE_TYPE_ARGUMENTS.replace_all(&imports, |caps: &regex::Captures<'_>| {
        let (whole, arguments) = (&caps[0], caps.get(1).unwrap());
        let start = arguments.start() - caps.get(0).unwrap().start();
        format!("{}{}{}", &whole[..start], " ".repeat(arguments.len()), &whole[start + arguments.len()..])
    }).into_owned())
}

fn declared_identities<'a>(
    node: Node<'a>,
    source: &str,
) -> Result<Option<(Node<'a>, Vec<String>)>> {
    let statement = node
        .parent()
        .filter(|parent| parent.kind() == "expression_statement")
        .unwrap_or(node);
    let Some(comment) = statement
        .prev_named_sibling()
        .filter(|prev| prev.kind() == "comment")
    else {
        return Ok(None);
    };
    let Some(raw) = text(comment, source).strip_prefix("// cas-stability-identities:") else {
        return Ok(None);
    };
    if comment.end_position().row + 1 != statement.start_position().row {
        bail!("stability identities must immediately precede their registration");
    }
    let names: Vec<String> =
        serde_json::from_str(raw.trim()).context("invalid stability identity declaration")?;
    let unique: BTreeSet<_> = names.iter().collect();
    if names.is_empty()
        || unique.len() != names.len()
        || names.iter().any(|name| name.trim().is_empty())
    {
        bail!("stability identities must be nonempty and unique");
    }
    Ok(Some((comment, names)))
}

fn contains_binding(node: Node<'_>, name: &str, source: &str) -> bool {
    if matches!(
        node.kind(),
        "identifier" | "shorthand_property_identifier_pattern"
    ) {
        return text(node, source) == name;
    }
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .any(|child| contains_binding(child, name, source))
}

/// Resolve only a directly initialized lexical const. Unsupported nearer bindings
/// are terminal: never search past a shadowing parameter, let, import or pattern.
fn callback_binding<'a>(call: Node<'a>, callback: Node<'a>, source: &str) -> Result<Node<'a>> {
    if callback.kind() != "identifier" {
        bail!("declared stability callback must be a local const identifier");
    }
    let name = text(callback, source);
    let mut parent = call.parent();
    while let Some(scope) = parent {
        if matches!(scope.kind(), "program" | "statement_block") {
            let mut matches = Vec::new();
            let mut cursor = scope.walk();
            for statement in scope.named_children(&mut cursor) {
                if matches!(
                    statement.kind(),
                    "lexical_declaration" | "variable_declaration"
                ) {
                    let mut cursor = statement.walk();
                    for binding in statement.named_children(&mut cursor) {
                        if binding.kind() == "variable_declarator"
                            && binding
                                .child_by_field_name("name")
                                .is_some_and(|pattern| contains_binding(pattern, name, source))
                        {
                            matches.push((statement, binding));
                        }
                    }
                } else if statement
                    .child_by_field_name("name")
                    .is_some_and(|binding| text(binding, source) == name)
                    || (statement.kind() == "import_statement"
                        && contains_binding(statement, name, source))
                {
                    bail!("unsupported lexical stability callback binding: {name}");
                }
            }
            if !matches.is_empty() {
                if matches.len() != 1 {
                    bail!("ambiguous lexical stability callback binding: {name}");
                }
                let (statement, binding) = matches[0];
                if statement
                    .child(0)
                    .is_none_or(|keyword| keyword.kind() != "const")
                    || binding
                        .child_by_field_name("name")
                        .is_none_or(|id| id.kind() != "identifier")
                    || binding.child_by_field_name("value").is_none_or(|value| {
                        !matches!(value.kind(), "arrow_function" | "function_expression")
                    })
                {
                    bail!(
                        "stability callback must be initialized directly as a const function: {name}"
                    );
                }
                return Ok(binding);
            }
        }
        if matches!(
            scope.kind(),
            "arrow_function" | "function_expression" | "function_declaration"
        ) {
            // Do not infer captured callbacks across a function boundary. A var
            // in a nested block can hoist and shadow an outer lexical binding.
            bail!("stability callback must be local to the registering function: {name}");
        }
        if matches!(
            scope.kind(),
            "for_in_statement" | "for_statement" | "catch_clause"
        ) && ["left", "initializer", "parameter"]
            .into_iter()
            .any(|field| {
                scope
                    .child_by_field_name(field)
                    .is_some_and(|binding| contains_binding(binding, name, source))
            })
        {
            bail!("stability callback is shadowed by a control binding: {name}");
        }
        parent = scope.parent();
    }
    bail!("unresolved local stability callback: {name}")
}

fn control_headers<'a>(
    node: Node<'a>,
    source: &'a str,
    aliases: &BTreeMap<String, String>,
) -> Vec<(usize, usize, &'a str)> {
    let mut headers = Vec::new();
    let mut parent = node.parent();
    while let Some(scope) = parent {
        let body = match scope.kind() {
            "for_in_statement" | "for_statement" | "while_statement" | "switch_statement" => {
                scope.child_by_field_name("body")
            }
            "if_statement" => scope.child_by_field_name("consequence"),
            "call_expression"
                if declaration(scope, source, aliases).is_some_and(|(suite, _, _)| suite) =>
            {
                scope.child_by_field_name("arguments").and_then(|args| {
                    let mut cursor = args.walk();
                    args.named_children(&mut cursor)
                        .find(|arg| matches!(arg.kind(), "arrow_function" | "function_expression"))
                })
            }
            _ => None,
        };
        if let Some(body) = body {
            headers.push((
                scope.start_position().row + 1,
                body.start_position().row + 1,
                &source[scope.start_byte()..body.start_byte()],
            ));
        }
        parent = scope.parent();
    }
    headers
}

pub(super) fn declared_sites(path: &str, source: &str) -> Result<Vec<DeclaredSite>> {
    fn collect(
        node: Node<'_>,
        source: &str,
        aliases: &BTreeMap<String, String>,
        sites: &mut Vec<DeclaredSite>,
    ) -> Result<()> {
        if node.kind() == "call_expression"
            && declaration(node, source, aliases)
                .is_some_and(|(suite, supported, _)| !suite && supported)
            && let Some((_, names)) = declared_identities(node, source)?
        {
            sites.push(DeclaredSite {
                line: node.start_position().row + 1,
                column: node.start_position().column + 1,
                names,
            });
            return Ok(());
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            collect(child, source, aliases, sites)?;
        }
        Ok(())
    }
    let tree = source_tree(path, source)?;
    let mut aliases = BTreeMap::new();
    imported_aliases(tree.root_node(), source, &mut aliases);
    let mut sites = Vec::new();
    collect(tree.root_node(), source, &aliases, &mut sites)?;
    Ok(sites)
}

const UNRESOLVED_API: &str = "unresolved-test-api";
/// Alias-map prefix for an alias of an environment-gated registration.
const GATED_API: &str = "environment-gated:";

fn imported_aliases(node: Node<'_>, source: &str, aliases: &mut BTreeMap<String, String>) {
    if node.kind() == "import_specifier"
        && let Some(name) = node.child_by_field_name("name")
    {
        let name = text(name, source);
        if matches!(name, "test" | "it" | "describe")
            && let Some(alias) = node.child_by_field_name("alias")
        {
            aliases.insert(text(alias, source).to_string(), name.to_string());
        }
    }
    // `const suite = cond ? describe : describe.skip;` aliases a conditional callee.
    if node.kind() == "variable_declarator"
        && let (Some(name), Some(value)) = (node.child_by_field_name("name"), node.child_by_field_name("value"))
        && name.kind() == "identifier"
        && matches!(value.kind(), "parenthesized_expression" | "ternary_expression")
    {
        let api = match callee(value, source, aliases, false) {
            Some((suite, true)) => Some(format!(
                "{}{}",
                if environment_gate(value, source, aliases) { GATED_API } else { "" },
                if suite { "describe" } else { "test" }
            )),
            _ if unresolved_callee(value, source, aliases) => Some(UNRESOLVED_API.to_string()),
            _ => None,
        };
        if let Some(api) = api { aliases.insert(text(name, source).to_string(), api); }
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        imported_aliases(child, source, aliases);
    }
}

fn reject_retry_configuration(
    node: Node<'_>,
    source: &str,
    path: &str,
    aliases: &BTreeMap<String, String>,
    test_options: bool,
) -> Result<()> {
    if node.kind() == "pair"
        && let Some(key) = node.child_by_field_name("key")
    {
        let key = text(key, source).trim_matches(['\'', '"']);
        let mut call = node.parent();
        while call.is_some_and(|parent| parent.kind() != "call_expression") {
            call = call.and_then(|parent| parent.parent());
        }
        let runner_option = call.is_some_and(|call| {
            (test_options && declaration(call, source, aliases).is_some())
                || call
                    .child_by_field_name("function")
                    .is_some_and(|function| text(function, source) == "test.describe.configure")
        });
        if runner_option
            && matches!(key, "retry" | "retries")
            && node
                .child_by_field_name("value")
                .is_none_or(|value| text(value, source) != "0")
        {
            bail!(
                "{path}: nonzero or dynamic retry configuration cannot supply stability evidence; disable retries"
            );
        }
    }
    if node.kind() == "call_expression"
        && node
            .child_by_field_name("function")
            .is_some_and(|function| text(function, source).ends_with(".retryTimes"))
    {
        let count = node
            .child_by_field_name("arguments")
            .and_then(|args| args.named_child(0));
        if count.is_none_or(|value| text(value, source) != "0") {
            bail!("{path}: jest.retryTimes must be zero for stability evidence");
        }
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        reject_retry_configuration(child, source, path, aliases, test_options)?;
    }
    Ok(())
}

/// Explicit disabled registrations do not promise a passing runtime result.
/// Conditional skipIf/runIf and mixed conditional aliases still owe real proof.
fn skipped_registration(function: Node<'_>, source: &str) -> bool {
    match function.kind() {
        "member_expression" => {
            function.child_by_field_name("property").is_some_and(|property|
                matches!(text(property, source), "skip" | "todo" | "fixme"))
                || function.child_by_field_name("object").is_some_and(|object| skipped_registration(object, source))
        }
        "call_expression" => function.child_by_field_name("function").is_some_and(|callee| skipped_registration(callee, source)),
        "parenthesized_expression" => function.named_child(0).is_some_and(|inner| skipped_registration(inner, source)),
        _ => false,
    }
}

/// GH #2223: `(env ? it : it.skip)`, `skipIf`/`runIf` and aliases of them let
/// the environment decide whether the case runs, so a skipped run is by design.
fn environment_gate(function: Node<'_>, source: &str, aliases: &BTreeMap<String, String>) -> bool {
    match function.kind() {
        "call_expression" => function.child_by_field_name("function").is_some_and(|inner| {
            inner.child_by_field_name("property").is_some_and(|property| matches!(text(property, source), "skipIf" | "runIf"))
                || environment_gate(inner, source, aliases)
        }),
        "member_expression" => function.child_by_field_name("object").is_some_and(|object| environment_gate(object, source, aliases)),
        "parenthesized_expression" => function.named_child(0).is_some_and(|inner| environment_gate(inner, source, aliases)),
        "ternary_expression" => ["consequence", "alternative"].into_iter().any(|field| {
            function.child_by_field_name(field).is_some_and(|branch| skipped_registration(branch, source) || environment_gate(branch, source, aliases))
        }),
        "identifier" => aliases.get(text(function, source)).is_some_and(|api| api.starts_with(GATED_API)),
        _ => false,
    }
}

// gate-audit[force]: Suite-header changes include descendant tests in the selected proof; this broadens test coverage and never bypasses a refusal.
// gate-audit[strict]: selector Chooses the changed-scope pass that raises G-61 for an unresolvable callee or title; the non-strict inventory pass never selects tests for proof.
// gate-audit[unresolved]: selector Inherited title-resolution state; it only makes a changed test fail closed and never accepts a refused identity.
// gate-audit[gated]: selector Inherited environment-gate state; it labels selected identities and never removes one from the proof selection.
#[allow(clippy::too_many_arguments)]
fn walk(
    node: Node<'_>,
    source: &str,
    path: &str,
    lines: &[(usize, usize)],
    suites: &[String],
    unresolved: bool,
    templated: bool,
    gated: bool,
    force: bool,
    strict: bool,
    aliases: &BTreeMap<String, String>,
    tests: &mut Vec<(Identity, String, Option<Expansion>)>,
) -> Result<()> {
    if strict
        && node.kind() == "call_expression"
        && (force || overlaps(node, lines))
        && let Some(function) = node.child_by_field_name("function")
        && unresolved_callee(function, source, aliases)
    {
        bail!(crate::gates::tag(
            "G-61",
            format!(
                "cannot resolve the test callee at {path}:{}: both branches of a conditional must be the same describe/test kind; use them directly",
                node.start_position().row + 1
            )
        ));
    }
    if node.kind() == "call_expression"
        && let Some((suite, supported, each)) = declaration(node, source, aliases)
    {
        if node.child_by_field_name("function").is_some_and(|function| skipped_registration(function, source)) {
            return Ok(());
        }
        let gated = gated || node.child_by_field_name("function").is_some_and(|function| environment_gate(function, source, aliases));
        let args = node
            .child_by_field_name("arguments")
            .context("test arguments")?;
        let first = args.named_child(0);
        let mut name = first.and_then(|name| title(name, source));
        let inherited_template = templated;
        let mut templated = templated || each;
        if suite && supported && name.is_none() && let Some(pattern) = dynamic_suite_title(first, source) {
            name = Some(pattern);
            templated = true;
        }
        let unresolved = unresolved || !supported || name.is_none();
        let mut cursor = args.walk();
        let callback = args
            .named_children(&mut cursor)
            .find(|arg| matches!(arg.kind(), "arrow_function" | "function_expression"));
        if !suite && let Some((comment, names)) = declared_identities(node, source)? {
            if !supported || callback.is_some() {
                bail!("explicit stability identities require a supported local shared callback");
            }
            let mut cursor = args.walk();
            let argument = args
                .named_children(&mut cursor)
                .last()
                .context("declared stability callback missing")?;
            let binding = callback_binding(node, argument, source)?;
            let headers = control_headers(node, source, aliases);
            let changed = force
                || overlaps(node, lines)
                || overlaps(comment, lines)
                || overlaps(binding, lines)
                || headers.iter().any(|(first, last, _)| {
                    lines
                        .iter()
                        .any(|(start, end)| start <= last && end >= first)
                });
            if changed {
                if strict {
                    reject_retry_configuration(node, source, path, aliases, true)?;
                }
                let fingerprint = serde_json::to_string(&(
                    text(comment, source),
                    text(node, source),
                    text(binding, source),
                    headers.iter().map(|(_, _, text)| text).collect::<Vec<_>>(),
                ))?;
                for name in names {
                    tests.push((Identity { environment_gated: gated, ..Identity::exact(path, name) }, fingerprint.clone(), None));
                }
            }
            return Ok(());
        }
        let mut cursor = args.walk();
        let external_callback = callback.is_none()
            && args
                .named_children(&mut cursor)
                .skip(1)
                .any(|arg| arg.kind() == "identifier");
        let external_changed = external_callback && {
            let mut cursor = args.walk();
            force || overlaps(node, lines)
                || args.named_children(&mut cursor).skip(1)
                    .filter(|arg| arg.kind() == "identifier")
                    .any(|argument| callback_scope_changed(tree_root(node), text(argument, source), source, lines))
                || control_headers(node, source, aliases).iter().any(|(first, last, _)|
                    lines.iter().any(|(start, end)| start <= last && end >= first))
        };
        if strict && (external_changed || (suite && supported && callback.is_none() && (force || overlaps(node, lines)))) {
            bail!(
                "cannot resolve changed test scope at {path}:{}: out-of-line callbacks require explicit source-to-runtime identities",
                node.start_position().row + 1
            );
        }
        if suite {
            let mut nested = suites.to_vec();
            if let Some(name) = name {
                nested.push(name);
            }
            let header_changed = lines.iter().any(|(start, end)| {
                *end >= node.start_position().row + 1
                    && *start
                        <= callback.map_or(node.start_position().row + 1, |cb| {
                            cb.start_position().row + 1
                        })
            });
            if let Some(callback) = callback {
                return walk(
                    callback,
                    source,
                    path,
                    lines,
                    &nested,
                    unresolved,
                    templated,
                    gated,
                    force || header_changed,
                    strict,
                    aliases,
                    tests,
                );
            }
        } else {
            if force || overlaps(node, lines) {
                if strict {
                    reject_retry_configuration(node, source, path, aliases, true)?;
                }
                if unresolved {
                    if !strict {
                        return Ok(());
                    }
                    bail!(
                        "cannot resolve changed test at {path}:{}: dynamic/parameterized test title; provide a static test identity",
                        node.start_position().row + 1
                    );
                }
                let mut names = suites.to_vec();
                let own_title = name.expect("resolved title");
                let expansion = (each && !inherited_template)
                    .then(|| expand_table(node, source, &own_title, &suites.iter().map(|suite| format!("{suite} ")).collect::<String>()))
                    .flatten();
                names.push(own_title);
                tests.push((
                    Identity {
                        path: path.to_string(),
                        name: names.join(" "),
                        parameterized: templated,
                        environment_gated: gated,
                    },
                    text(node, source).to_string(),
                    expansion,
                ));
            }
            // Test bodies cannot declare additional runnable tests.
            return Ok(());
        }
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        walk(
            child, source, path, lines, suites, unresolved, templated, gated, force, strict, aliases,
            tests,
        )?;
    }
    Ok(())
}

/// The names `it.each([...])(title, fn)` registers under Vitest 4, one per row,
/// when its table is an array literal of plain values and its title is static,
/// takes `%s` / `%#` / `%$` arguments from literal rows, or takes `$key` values
/// from literal object rows. `prefix` is the enclosing suites' names, each
/// followed by a space. Anything whose exact Vitest rendering is not known
/// (other `%` directives, nested keys, long or quoted strings, objects, a
/// variable or spread table) gives `None`.
fn unwrapped(mut node: Node<'_>) -> Node<'_> {
    while matches!(node.kind(), "as_expression" | "satisfies_expression" | "parenthesized_expression" | "non_null_expression")
        && let Some(inner) = node.named_child(0)
    {
        node = inner;
    }
    node
}

fn expand_table(call: Node<'_>, source: &str, title: &str, prefix: &str) -> Option<Expansion> {
    let arguments = call.child_by_field_name("function")?.child_by_field_name("arguments")?;
    let table = unwrapped(arguments.named_child(0).filter(|_| arguments.named_child_count() == 1)?);
    if table.kind() != "array" {
        return None;
    }
    let mut rows = Vec::new();
    let mut cursor = table.walk();
    let mut previous_comma = true;
    for child in table.children(&mut cursor) {
        match child.kind() {
            "[" | "]" | "comment" => {}
            "," if previous_comma => return None,
            "," => previous_comma = true,
            "spread_element" => return None,
            _ => {
                rows.push(unwrapped(child));
                previous_comma = false;
            }
        }
    }
    let properties = dollar_keys(title);
    let mut names = Expansion::new();
    for (index, row) in rows.iter().enumerate() {
        let name = match (title.contains('%'), properties.is_empty()) {
            (false, true) => title.to_string(),
            (true, true) => percent_title(title, index, *row, source)?,
            (false, false) => dollar_title(title, *row, source)?,
            (true, false) => return None,
        };
        *names.entry(format!("{prefix}{name}")).or_default() += 1;
    }
    Some(names)
}

/// The `$key` placeholders Vitest substitutes (`\$([$\w.]+)`), in order.
fn dollar_keys(title: &str) -> Vec<String> {
    let mut keys = Vec::new();
    let mut chars = title.char_indices().peekable();
    while let Some((at, ch)) = chars.next() {
        if ch != '$' {
            continue;
        }
        let mut end = at + 1;
        while let Some(&(next, ch)) = chars.peek() {
            if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '$' | '.') {
                end = next + ch.len_utf8();
                chars.next();
            } else {
                break;
            }
        }
        if end > at + 1 {
            keys.push(title[at + 1..end].to_string());
        }
    }
    keys
}

/// `%s` arguments come from a row array, or are the row itself; a missing one
/// renders as `undefined`. `%#` is the row index and `%$` that plus one.
fn percent_title(title: &str, index: usize, row: Node<'_>, source: &str) -> Option<String> {
    let mut args = Vec::new();
    if row.kind() == "array" {
        let mut cursor = row.walk();
        let mut previous_comma = true;
        for child in row.children(&mut cursor) {
            match child.kind() {
                "[" | "]" | "comment" => {}
                "," if previous_comma => return None,
                "," => previous_comma = true,
                _ => {
                    args.push(unwrapped(child));
                    previous_comma = false;
                }
            }
        }
    } else {
        args.push(row);
    }
    let mut args = args.into_iter();
    let mut name = String::new();
    let mut chars = title.chars();
    while let Some(ch) = chars.next() {
        if ch != '%' {
            name.push(ch);
            continue;
        }
        match chars.next()? {
            's' => name.push_str(&match args.next() {
                Some(arg) => plain_literal(arg, source)?,
                None => "undefined".into(),
            }),
            '#' => name.push_str(&index.to_string()),
            '$' => name.push_str(&(index + 1).to_string()),
            _ => return None,
        }
    }
    Some(name)
}

/// Each `$key` is the row object's value as Vitest displays it (strings in
/// single quotes, `0` as `+0`, a missing key as `undefined`).
fn dollar_title(pattern: &str, row: Node<'_>, source: &str) -> Option<String> {
    if row.kind() != "object" {
        return None;
    }
    let mut values = BTreeMap::new();
    let mut cursor = row.walk();
    for pair in row.named_children(&mut cursor) {
        match pair.kind() {
            "comment" => {}
            "pair" => {
                let key = pair.child_by_field_name("key")?;
                let key = match key.kind() {
                    "property_identifier" => text(key, source).to_string(),
                    "string" => title(key, source)?,
                    _ => return None,
                };
                values.insert(key, quoted_literal(unwrapped(pair.child_by_field_name("value")?), source)?);
            }
            _ => return None,
        }
    }
    let mut name = String::new();
    let mut rest = pattern;
    while let Some(at) = rest.find('$') {
        name.push_str(&rest[..at]);
        let tail = &rest[at + 1..];
        let end = tail
            .find(|ch: char| !(ch.is_ascii_alphanumeric() || matches!(ch, '_' | '$' | '.')))
            .unwrap_or(tail.len());
        let key = &tail[..end];
        if key.is_empty() {
            name.push('$');
        } else if key.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_') {
            name.push_str(values.get(key).map_or("undefined", String::as_str));
        } else {
            return None;
        }
        rest = &tail[end..];
    }
    name.push_str(rest);
    Some(name)
}

/// A literal Vitest prints under `%s`: strings raw, numbers, `true`, `false`,
/// `null`, `undefined`. A `$` in a string would be re-read as a placeholder.
fn plain_literal(node: Node<'_>, source: &str) -> Option<String> {
    match node.kind() {
        "string" => title(node, source).filter(|value| !value.contains('$')),
        _ => scalar_literal(node, source),
    }
}

/// A literal Vitest prints for `$key`: `plain_literal` except strings are
/// single-quoted (short, plain ones only) and `0` prints as `+0`.
fn quoted_literal(node: Node<'_>, source: &str) -> Option<String> {
    match node.kind() {
        "string" => title(node, source)
            .filter(|value| {
                value.len() <= 30
                    && value.chars().all(|ch| ch.is_ascii_alphanumeric() || " _.,:;!?()+=#@*/-".contains(ch))
            })
            .map(|value| format!("'{value}'")),
        _ => scalar_literal(node, source).map(|value| if value == "0" { "+0".into() } else { value }),
    }
}

fn scalar_literal(node: Node<'_>, source: &str) -> Option<String> {
    let literal = text(node, source);
    match node.kind() {
        "true" | "false" | "null" | "undefined" => Some(literal.to_string()),
        "number" => plain_number(literal),
        "unary_expression" if literal.starts_with('-') => {
            let number = plain_number(literal[1..].trim())?;
            (number != "0").then(|| format!("-{number}"))
        }
        _ => None,
    }
}

/// A decimal literal whose JavaScript string form is its own text.
fn plain_number(literal: &str) -> Option<String> {
    let (whole, fraction) = literal.split_once('.').unwrap_or((literal, ""));
    let plain = whole.chars().all(|ch| ch.is_ascii_digit())
        && (whole == "0" || !whole.starts_with('0'))
        && !whole.is_empty()
        && whole.len() <= 15
        && fraction.len() <= 15
        && fraction.chars().all(|ch| ch.is_ascii_digit())
        && (fraction.is_empty() && !literal.contains('.') || fraction.ends_with(|ch| ch != '0'));
    plain.then(|| literal.to_string())
}

fn tree_root(mut node: Node<'_>) -> Node<'_> {
    while let Some(parent) = node.parent() { node = parent; }
    node
}

/// An unchanged registration can still owe proof when its callback changed.
/// Include unsupported binding forms conservatively; discovery will widen them.
fn callback_scope_changed(node: Node<'_>, name: &str, source: &str, lines: &[(usize, usize)]) -> bool {
    if matches!(node.kind(), "variable_declarator" | "function_declaration" | "generator_function_declaration" | "import_statement")
        && (node.child_by_field_name("name").is_some_and(|binding| contains_binding(binding, name, source))
            || (node.kind() == "import_statement" && contains_binding(node, name, source)))
        && overlaps(node, lines)
    {
        return true;
    }
    let mut cursor = node.walk();
    node.named_children(&mut cursor).any(|child| callback_scope_changed(child, name, source, lines))
}
