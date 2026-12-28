//! Resolve changed Rust tests through the delivered Cargo/module tree.
use super::*;
use tree_sitter::{Node, Parser};

#[derive(Clone)]
pub struct Test {
    pub identity: Identity,
    pub package: String,
    pub harness: Option<String>,
    source: String,
    parameterized: bool,
    feature_gated: bool,
    /// `#[ignore]`: a capped run skips it, so its passes can never include it.
    ignored: bool,
    /// GH #2320: the operating systems its `cfg(target_os)` gates (on the
    /// function, its modules or its file) let it build on; `None` is any OS.
    pub platforms: Option<BTreeSet<String>>,
}

#[derive(Debug, thiserror::Error)]
#[error("STABILITY_TEST_NOT_DISCOVERABLE: {0}::{1}; wire the test into a Cargo target before park")]
pub struct MissingTest(String, String);

fn text<'a>(node: Node<'_>, source: &'a str) -> &'a str {
    &source[node.byte_range()]
}

fn attributes<'a>(node: Node<'_>, source: &'a str) -> Vec<(usize, &'a str)> {
    let mut attributes = Vec::new();
    let mut previous = node.prev_named_sibling();
    while let Some(node) = previous {
        match node.kind() {
            "attribute_item" => attributes.push((node.start_byte(), text(node, source))),
            "line_comment" | "block_comment" => {},
            _ => break,
        }
        previous = node.prev_named_sibling();
    }
    attributes
}

/// The operating systems a `#[cfg(..)]` or `#![cfg(..)]` attribute allows, when
/// it decides `target_os`; `None` when it does not (or cannot be read), so an
/// unrecognised gate never excuses a test from its host.
fn cfg_platforms(attribute: &str) -> Option<BTreeSet<String>> {
    let compact = attribute.chars().filter(|ch| !ch.is_whitespace()).collect::<String>();
    let predicate = compact.strip_prefix("#[cfg(").or_else(|| compact.strip_prefix("#![cfg("))?.strip_suffix(")]")?;
    predicate_platforms(predicate)
}

fn predicate_platforms(predicate: &str) -> Option<BTreeSet<String>> {
    if let Some(os) = predicate.strip_prefix("target_os=") {
        return Some(BTreeSet::from([os.strip_prefix('"')?.strip_suffix('"')?.to_owned()]));
    }
    let (operator, inner) = predicate.split_once('(')?;
    let inner = inner.strip_suffix(')')?;
    let mut parts = Vec::new();
    let (mut depth, mut quoted, mut start) = (0usize, false, 0);
    for (index, ch) in inner.char_indices() {
        match ch {
            '"' => quoted = !quoted,
            '(' if !quoted => depth += 1,
            ')' if !quoted => depth = depth.checked_sub(1)?,
            ',' if !quoted && depth == 0 => {
                parts.push(&inner[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(&inner[start..]);
    let parts = parts.into_iter().filter(|part| !part.is_empty()).map(predicate_platforms);
    match operator {
        "any" => parts.collect::<Option<Vec<_>>>().map(|sets| sets.into_iter().flatten().collect()),
        "all" => parts.flatten().reduce(|left, right| left.intersection(&right).cloned().collect()),
        _ => None,
    }
}

fn narrow(platforms: Option<&BTreeSet<String>>, attributes: impl IntoIterator<Item = Option<BTreeSet<String>>>) -> Option<BTreeSet<String>> {
    attributes.into_iter().flatten().fold(platforms.cloned(), |held, gate| Some(match held {
        Some(held) => held.intersection(&gate).cloned().collect(),
        None => gate,
    }))
}

fn join(directory: &str, path: &str) -> Result<String> {
    normalize_repo_path(directory, path).context("STABILITY_SOURCE_PATH: module escapes repository")
}

fn is_include(node: Node<'_>, source: &str) -> bool {
    let Some(name) = node.child_by_field_name("macro") else { return false; };
    match name.kind() {
        "identifier" => text(name, source) == "include",
        "scoped_identifier" => {
            let Some(scope) = name.child_by_field_name("path") else { return false; };
            let scope = if scope.kind() == "scoped_identifier" && scope.child_by_field_name("path").is_none() {
                scope.child_by_field_name("name").unwrap_or(scope)
            } else {
                scope
            };
            matches!(text(scope, source), "std" | "core")
                && name.child_by_field_name("name").is_some_and(|name| text(name, source) == "include")
        }
        _ => false,
    }
}

fn include_path(body: Node<'_>, source: &str) -> Option<String> {
    let mut cursor = body.walk();
    let mut tokens = body.children(&mut cursor).filter(|token| {
        !matches!(token.kind(), "(" | ")" | "[" | "]" | "{" | "}" | "line_comment" | "block_comment")
    });
    let literal = tokens.next()?;
    if tokens.next().is_some_and(|token| token.kind() != ",") || tokens.next().is_some() {
        return None;
    }
    let value = text(literal, source).replace("\r\n", "\n");
    match literal.kind() {
        "raw_string_literal" => {
            let (hashes, contents) = value.strip_prefix('r')?.split_once('"')?;
            Some(contents.strip_suffix(hashes)?.strip_suffix('"')?.into())
        }
        "string_literal" => decode_string(value.strip_prefix('"')?.strip_suffix('"')?),
        _ => None,
    }
}

fn decode_string(value: &str) -> Option<String> {
    let mut decoded = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            decoded.push(ch);
            continue;
        }
        decoded.push(match chars.next()? {
            escaped @ ('\\' | '"' | '\'') => escaped,
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            '0' => '\0',
            'x' => {
                let high = chars.next()?.to_digit(16)?;
                let low = chars.next()?.to_digit(16)?;
                char::from_u32(high * 16 + low).filter(char::is_ascii)?
            }
            'u' => {
                let (digits, rest) = chars.as_str().strip_prefix('{')?.split_once('}')?;
                let digits = digits.replace('_', "");
                chars = rest.chars();
                char::from_u32(u32::from_str_radix(&digits, 16).ok()?)?
            }
            '\n' => {
                chars = chars.as_str().trim_start_matches([' ', '\t', '\n', '\r']).chars();
                continue;
            }
            _ => return None,
        });
    }
    Some(decoded)
}

struct Inventory<'a> {
    sources: BTreeMap<&'a str, &'a str>,
    parser: Parser,
    tests: Vec<Test>,
    errors: Vec<(String, String)>,
    visited: BTreeSet<(String, String, String, Option<String>)>,
    /// The `target_os` gate of the module being walked.
    platforms: Option<BTreeSet<String>>,
}

fn feature_gate(attr: &str) -> bool {
    let compact = attr.split_whitespace().collect::<String>();
    (compact.starts_with("#[cfg(") || compact.starts_with("#![cfg(")) && compact.contains("feature=")
}

impl Inventory<'_> {
    fn file(&mut self, path: &str, prefix: &str, directory: &str, package: &str, harness: Option<&str>) -> Result<()> {
        if !self.visited.insert((path.into(), prefix.into(), package.into(), harness.map(str::to_owned))) {
            return Ok(());
        }
        let Some(source) = self.sources.get(path).copied() else { return Ok(()); };
        let tree = self.parser.parse(source, None).context("STABILITY_RUST_PARSE")?;
        // Recovery inside valid Rust bodies (for example a local `&raw`
        // borrow) must not reject unrelated tests. Discover function/module
        // structure here; the capped Cargo run checks Rust validity.
        self.items(tree.root_node(), source, path, prefix, directory, package, harness)
    }

    #[allow(clippy::too_many_arguments)]
    fn items(&mut self, node: Node<'_>, source: &str, path: &str, prefix: &str,
        directory: &str, package: &str, harness: Option<&str>) -> Result<()> {
        let outer = self.platforms.clone();
        let mut cursor = node.walk();
        let inner = node.named_children(&mut cursor).filter(|child| child.kind() == "inner_attribute_item")
            .map(|child| text(child, source)).collect::<Vec<_>>();
        self.platforms = narrow(outer.as_ref(), inner.iter().map(|attr| cfg_platforms(attr)));
        let first = self.tests.len();
        let result = self.walk(node, source, path, prefix, directory, package, harness);
        if inner.iter().any(|attr| feature_gate(attr)) {
            for test in &mut self.tests[first..] { test.feature_gated = true; }
        }
        self.platforms = outer;
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn walk(&mut self, node: Node<'_>, source: &str, path: &str, prefix: &str,
        directory: &str, package: &str, harness: Option<&str>) -> Result<()> {
        let mut cursor = node.walk();
        for node in node.named_children(&mut cursor) {
            let attrs = attributes(node, source);
            let first = self.tests.len();
            let result = (|| -> Result<()> {
            // A semicolon can place an item macro inside an expression statement.
            let node = if node.kind() == "expression_statement" {
                let Some(child) = node.named_child(0).filter(|child| child.kind() == "macro_invocation" && is_include(*child, source)) else {
                    return Ok(());
                };
                child
            } else {
                node
            };
            match node.kind() {
                "function_item" => {
                    static ATTRIBUTE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(||
                        regex::Regex::new(r"^#\[\s*(?:\w+::)*(test|rstest|test_case|test_matrix)\b").expect("test attribute regex"));
                    let attribute = &*ATTRIBUTE;
                    if !attrs.iter().any(|(_, attr)| attribute.is_match(attr)) { return Ok(()); }
                    let name = node.child_by_field_name("name").context("test name missing")?;
                    let name = text(name, source);
                    let name = if prefix.is_empty() { name.into() } else { format!("{prefix}::{name}") };
                    let begin = attrs.iter().map(|(start, _)| *start).min().unwrap_or(node.start_byte());
                    let platforms = narrow(self.platforms.as_ref(), attrs.iter().map(|(_, attr)| cfg_platforms(attr)));
                    self.tests.push(Test {
                        platforms,
                        feature_gated: false,
                        identity: Identity::exact(path, name), package: package.into(),
                        harness: harness.map(str::to_owned), source: source[begin..node.end_byte()].into(),
                        parameterized: attrs.iter().any(|(_, attr)| attribute.captures(attr)
                            .is_some_and(|kind| &kind[1] != "test")),
                        ignored: attrs.iter().any(|(_, attr)| attr.strip_prefix("#[")
                            .and_then(|attr| attr.trim_start().strip_prefix("ignore"))
                            .is_some_and(|rest| rest.trim_start().starts_with([']', '=']))),
                    });
                }
                "mod_item" => {
                    let name = text(node.child_by_field_name("name").context("module name missing")?, source);
                    let child_prefix = if prefix.is_empty() { name.into() } else { format!("{prefix}::{name}") };
                    let outer = self.platforms.clone();
                    self.platforms = narrow(outer.as_ref(), attrs.iter().map(|(_, attr)| cfg_platforms(attr)));
                    let walked = (|| -> Result<()> {
                    if let Some(body) = node.child_by_field_name("body") {
                        self.items(body, source, path, &child_prefix, &join(directory, name)?, package, harness)?;
                    } else {
                        static EXPLICIT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(||
                            regex::Regex::new(r#"^#\[\s*path\s*=\s*("(?:[^"\\]|\\.)*")\s*\]$"#).expect("module path regex"));
                        let explicit = &*EXPLICIT;
                        let explicit = attrs.iter().find_map(|(_, attr)| explicit.captures(attr))
                            .map(|capture| serde_json::from_str::<String>(&capture[1])).transpose()?;
                        let child = if let Some(explicit) = explicit.as_deref() {
                            join(path.rsplit_once('/').map_or("", |(parent, _)| parent), explicit)?
                        } else {
                            let sibling = join(directory, &format!("{name}.rs"))?;
                            if self.sources.contains_key(sibling.as_str()) { sibling }
                            else { join(directory, &format!("{name}/mod.rs"))? }
                        };
                        // Rust treats a #[path] file like mod.rs for child lookup.
                        let child_directory = if explicit.is_some() || child.ends_with("/mod.rs") {
                            child.rsplit_once('/').map_or("", |(parent, _)| parent)
                        } else {
                            child.trim_end_matches(".rs")
                        };
                        self.file(&child, &child_prefix, child_directory, package, harness)?;
                    }
                    Ok(())
                    })();
                    self.platforms = outer;
                    walked?;
                }
                "macro_invocation" => {
                    let mut children = node.walk();
                    let body = node.named_children(&mut children).find(|child| child.kind() == "token_tree");
                    if let Some(body) = body {
                        if is_include(node, source) {
                            let Some(included) = include_path(body, source) else { return Ok(()); };
                            let parent = path.rsplit_once('/').map_or("", |(parent, _)| parent);
                            let included = join(parent, &included)?;
                            let outer = self.platforms.clone();
                            self.platforms = narrow(outer.as_ref(), attrs.iter().map(|(_, attr)| cfg_platforms(attr)));
                            let walked = self.file(&included, prefix, directory, package, harness);
                            self.platforms = outer;
                            return walked;
                        }
                        let body = text(body, source);
                        if body.len() > 2 {
                            let inner = &body[1..body.len() - 1];
                            // Property-test macros retain static fn names even
                            // when their parameter grammar is not ordinary Rust.
                            let parsed = self.parser.parse(inner, None).context("STABILITY_MACRO_PARSE")?;
                            self.items(parsed.root_node(), inner, path, prefix, directory, package, harness)?;
                        }
                    }
                }
                "ERROR" => self.items(node, source, path, prefix, directory, package, harness)?,
                _ => {},
            }
            Ok(())
            })();
            // Mark descendants of a gated module as well as gated functions.
            if self.tests.len() > first && attrs.iter().any(|(_, attr)| feature_gate(attr)) {
                for test in &mut self.tests[first..] { test.feature_gated = true; }
            }
            if let Err(error) = result {
                // Keep independent module inputs discoverable. The caller
                // widens only an input whose own structure is uncertain.
                self.errors.push((path.to_string(), format!("{error:#}")));
            }
        }
        Ok(())
    }
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub static CLASSIFICATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
thread_local! {
    static INVENTORY_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn inventory(repo: &Path, head: &str, paths: &[String]) -> Result<(Vec<Test>, Vec<(String, String)>)> {
    let tree = delivered_tree(repo, head).context("STABILITY_DELIVERY_TREE")?;
    let manifests = paths.iter().filter(|path| path.ends_with(".rs"))
        .filter_map(|path| tree.manifest_dir_for_source(path)).collect::<BTreeSet<_>>();
    inventory_for_manifests(repo, head, &tree, &manifests)
}

fn inventory_for_manifests(
    repo: &Path,
    head: &str,
    tree: &DeliveredTree,
    manifests: &BTreeSet<String>,
) -> Result<(Vec<Test>, Vec<(String, String)>)> {
    #[cfg(test)]
    INVENTORY_BUILDS.set(INVENTORY_BUILDS.get() + 1);
    let sources = tree.rust_sources(repo).context("STABILITY_SOURCE_READ")?;
    let mut parser = Parser::new();
    parser.set_language(&tree_sitter_rust::LANGUAGE.into())?;
    let mut inventory = Inventory { parser, sources: sources.iter().map(|(path, body)| (path.as_str(), body.as_str())).collect(),
        tests: Vec::new(), errors: Vec::new(), visited: BTreeSet::new(), platforms: None };
    for directory in manifests {
        let manifest_path = if directory.is_empty() { "Cargo.toml".into() } else { format!("{directory}/Cargo.toml") };
        let manifest: toml::Value = toml::from_str(&git(repo, &["show", &format!("{head}:{manifest_path}")])?)?;
        let Some(package) = manifest.get("package").and_then(|package| package.get("name")).and_then(toml::Value::as_str) else { continue; };
        let library = manifest.get("lib").and_then(|lib| lib.get("path")).and_then(toml::Value::as_str).unwrap_or("src/lib.rs");
        let library = join(directory, library)?;
        let parent = library.rsplit_once('/').map_or("", |(parent, _)| parent);
        inventory.file(&library, "", parent, package, None)?;
        let mut harnesses = BTreeMap::new();
        for test in manifest.get("test").and_then(toml::Value::as_array).into_iter().flatten() {
            if let Some(name) = test.get("name").and_then(toml::Value::as_str) {
                let default = format!("tests/{name}.rs");
                harnesses.insert(name.to_owned(), join(directory, test.get("path").and_then(toml::Value::as_str).unwrap_or(&default))?);
            }
        }
        if manifest.get("package").and_then(|package| package.get("autotests")).and_then(toml::Value::as_bool) != Some(false) {
            let test_directory = join(directory, "tests")?;
            for path in inventory.sources.keys() {
                if let Some(relative) = path.strip_prefix(&format!("{test_directory}/")) {
                    if let Some(stem) = relative.strip_suffix(".rs").filter(|stem| !stem.contains('/')) {
                        harnesses.entry(stem.into()).or_insert_with(|| (*path).into());
                    } else if let Some(stem) = relative.strip_suffix("/main.rs").filter(|stem| !stem.contains('/')) {
                        harnesses.entry(stem.into()).or_insert_with(|| (*path).into());
                    }
                }
            }
        }
        for (name, path) in harnesses {
            let parent = path.rsplit_once('/').map_or("", |(parent, _)| parent);
            inventory.file(&path, "", parent, package, Some(&name))?;
        }
    }
    Ok((inventory.tests, inventory.errors))
}

// One synchronous discovery owns these snapshots. Reuse neither failures nor
// results across requests: a later close must reread its delivery and authority.
type Snapshot = (Vec<Test>, Vec<(String, String)>);

#[derive(Default)]
pub(super) struct Discovery {
    trees: BTreeMap<String, std::sync::Arc<DeliveredTree>>,
    inventories: BTreeMap<(String, BTreeSet<String>), std::sync::Arc<Snapshot>>,
}

impl Discovery {
    fn inventory(&mut self, repo: &Path, head: &str, paths: &[String]) -> Result<std::sync::Arc<Snapshot>> {
        if !self.trees.contains_key(head) {
            let tree = delivered_tree(repo, head).context("STABILITY_DELIVERY_TREE")?;
            self.trees.insert(head.to_owned(), tree);
        }
        let manifests = paths.iter().filter(|path| path.ends_with(".rs"))
            .filter_map(|path| self.trees[head].manifest_dir_for_source(path)).collect();
        let key = (head.to_owned(), manifests);
        if let Some(snapshot) = self.inventories.get(&key) {
            return Ok(std::sync::Arc::clone(snapshot));
        }
        let snapshot = std::sync::Arc::new(inventory(repo, head, paths)?);
        self.inventories.insert(key, std::sync::Arc::clone(&snapshot));
        Ok(snapshot)
    }

    pub(super) fn changed(&mut self, repo: &Path, base: &str, head: &str, paths: &[String]) -> Result<Vec<Test>> {
        let prior = self.inventory(repo, base, paths)?;
        let prior = prior.0.iter()
            .map(|test| ((&test.identity, &test.package, &test.harness), &test.source)).collect::<BTreeMap<_, _>>();
        let snapshot = self.inventory(repo, head, paths)?;
        let (current, errors) = snapshot.as_ref();
        if let Some((path, error)) = errors.iter().find(|(path, _)| paths.contains(path)) {
            return Err(anyhow::anyhow!("{path}: {error}"));
        }
        // A new test in an unreferenced source file must not silently disappear
        // from the gate. It either resolves through a Cargo root or needs repair.
        let tree = &self.trees[head];
        let sources = tree.rust_sources(repo).context("STABILITY_SOURCE_READ")?;
        for path in paths.iter().filter(|path| path.ends_with(".rs")) {
            if tree.manifest_dir_for_source(path).is_none() { continue; }
            let Some((_, source)) = sources.iter().find(|(source, _)| source == path) else { continue; };
            let mut parser = Parser::new();
            parser.set_language(&tree_sitter_rust::LANGUAGE.into())?;
            let parsed = parser.parse(source, None).context("STABILITY_RUST_PARSE")?;
            let mut standalone = Inventory { parser, sources: BTreeMap::new(), tests: Vec::new(), errors: Vec::new(), visited: BTreeSet::new(), platforms: None };
            standalone.items(parsed.root_node(), source, path, "", "", "", None)?;
            if let Some((_, error)) = standalone.errors.first() {
                return Err(anyhow::anyhow!("{path}: {error}"));
            }
            let source_tests = std::mem::take(&mut standalone.tests);
            let old = git(repo, &["show", &format!("{base}:{path}")]).unwrap_or_default();
            let parsed = standalone.parser.parse(&old, None).context("STABILITY_RUST_PARSE")?;
            standalone.items(parsed.root_node(), &old, path, "", "", "", None)?;
            let previous = standalone.tests.into_iter().map(|test| (test.identity.name, test.source)).collect::<BTreeMap<_, _>>();
            for test in source_tests {
                if previous.get(&test.identity.name) != Some(&test.source) && !current.iter().any(|resolved| resolved.identity.path == *path
                    && (resolved.identity.name == test.identity.name
                        || resolved.identity.name.ends_with(&format!("::{}", test.identity.name))))
                {
                    if let Some((source, error)) = errors.first() {
                        // An uncertain module graph cannot prove a test missing.
                        return Err(anyhow::anyhow!("{source}: {error}"));
                    }
                    return Err(MissingTest(path.clone(), test.identity.name).into());
                }
            }
        }
        Ok(current.iter().filter(|test| paths.contains(&test.identity.path)
            && prior.get(&(&test.identity, &test.package, &test.harness)).copied() != Some(&test.source)).cloned().collect())
    }
}

/// GH #2320: the operating systems each of these tests builds on at `head`,
/// for the tests a `cfg(target_os)` gate restricts. Ungated tests are absent.
pub fn platform_gates(repo: &Path, head: &str, tests: &[Identity]) -> Result<BTreeMap<Identity, BTreeSet<String>>> {
    let paths = tests.iter().filter(|test| test.path.ends_with(".rs")).map(|test| test.path.clone())
        .collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>();
    if paths.is_empty() { return Ok(BTreeMap::new()); }
    let (inventory, _) = inventory(repo, head, &paths)?;
    Ok(inventory.into_iter().filter(|test| tests.contains(&test.identity))
        .filter_map(|test| Some((test.identity, test.platforms?))).collect())
}

/// cas-fcb1: the package and harness that own each of these tests in the
/// delivered Cargo inventory (`None` harness is `--lib`). An explicit harness
/// owns its own file and the modules it imports, whatever their file names.
pub fn owners(repo: &Path, head: &str, tests: &[Identity]) -> Result<BTreeMap<Identity, (String, Option<String>)>> {
    let paths = tests.iter().filter(|test| test.path.ends_with(".rs")).map(|test| test.path.clone())
        .collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>();
    if paths.is_empty() { return Ok(BTreeMap::new()); }
    let (inventory, _) = inventory(repo, head, &paths)?;
    let mut owners = BTreeMap::new();
    for test in inventory.into_iter().filter(|test| tests.contains(&test.identity)) {
        owners.entry(test.identity).or_insert((test.package, test.harness));
    }
    Ok(owners)
}

pub fn changed(repo: &Path, base: &str, head: &str, paths: &[String]) -> Result<Vec<Test>> {
    Discovery::default().changed(repo, base, head, paths)
}

/// The one changed-test model (cas-e751): Rust tests whose source differs
/// between `base` (the merge-base with the target) and `head`. Park's
/// stability requirement and the capped runner's repeat set both read it,
/// so a delivery edit the target later superseded is owed by neither.
pub fn net_changed(repo: &Path, base: &str, head: &str) -> Result<Vec<Test>> {
    let paths = git_paths(repo, &["diff", "--name-only", "--no-renames", "-z", base, head, "--"])
        .context("STABILITY_DIFF_READ")?;
    changed(repo, base, head, &paths)
}

fn normalize_workspace_pattern(ws_root: &str, member: &str) -> Option<String> {
    let trimmed = member.trim().trim_end_matches('/');
    if trimmed.is_empty() || trimmed == "." {
        return Some(ws_root.to_owned());
    }
    let trimmed = trimmed.strip_prefix("./").unwrap_or(trimmed);
    normalize_repo_path(ws_root, trimmed)
}

fn workspace_pattern_matches(pattern: &str, dir: &str) -> Result<bool> {
    let compiled = glob::Pattern::new(pattern)
        .with_context(|| format!("invalid workspace glob pattern `{pattern}`"))?;
    let options = glob::MatchOptions {
        case_sensitive: true,
        require_literal_separator: true,
        require_literal_leading_dot: false,
    };
    Ok(compiled.matches_with(dir, options))
}

fn is_vendor_dir(dir: &str) -> bool {
    dir == "vendor" || dir.starts_with("vendor/")
}

fn workspace_dir_excluded(excludes: &[String], dir: &str) -> Result<bool> {
    for exc in excludes {
        if workspace_pattern_matches(exc, dir)? {
            return Ok(true);
        }
        if !exc.is_empty() {
            let mut cur = dir;
            while let Some((parent, _)) = cur.rsplit_once('/') {
                if workspace_pattern_matches(exc, parent)? {
                    return Ok(true);
                }
                cur = parent;
            }
        }
    }
    Ok(false)
}

fn expand_workspace_root(
    repo: &Path,
    head: &str,
    tree: &DeliveredTree,
    ws_root: &str,
    members: &mut BTreeSet<String>,
) -> Result<()> {
    let manifest_path = if ws_root.is_empty() {
        "Cargo.toml".to_owned()
    } else {
        format!("{ws_root}/Cargo.toml")
    };
    let raw = git(repo, &["show", &format!("{head}:{manifest_path}")])
        .with_context(|| format!("STABILITY_MANIFEST_READ: {manifest_path}"))?;
    let manifest: toml::Value = toml::from_str(&raw)
        .with_context(|| format!("STABILITY_MANIFEST_PARSE: {manifest_path}"))?;
    if manifest.get("package").is_some() {
        members.insert(ws_root.to_owned());
    }
    if let Some(workspace) = manifest.get("workspace") {
        let excludes: Vec<String> = workspace
            .get("exclude")
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(toml::Value::as_str)
            .filter_map(|pat| normalize_workspace_pattern(ws_root, pat))
            .collect();
        for member in workspace
            .get("members")
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(toml::Value::as_str)
        {
            let Some(pattern) = normalize_workspace_pattern(ws_root, member) else {
                continue;
            };
            for dir in &tree.manifests {
                if !workspace_dir_excluded(&excludes, dir)? && workspace_pattern_matches(&pattern, dir)? {
                    members.insert(dir.clone());
                }
            }
        }
    }
    Ok(())
}

fn expand_manifest_once(
    repo: &Path,
    head: &str,
    tree: &DeliveredTree,
    dir: &str,
    expanded: &mut BTreeSet<String>,
    members: &mut BTreeSet<String>,
) -> Result<()> {
    if expanded.insert(dir.to_owned()) {
        expand_workspace_root(repo, head, tree, dir, members)?;
    }
    Ok(())
}

fn workspace_manifest_dirs(
    repo: &Path,
    head: &str,
    tree: &DeliveredTree,
    paths: &[String],
) -> Result<BTreeSet<String>> {
    if tree.manifests.is_empty() {
        return Ok(BTreeSet::new());
    }
    let mut members = BTreeSet::new();
    let mut expanded = BTreeSet::new();
    if tree.manifests.contains("") {
        expand_manifest_once(repo, head, tree, "", &mut expanded, &mut members)?;
    } else {
        for dir in &tree.manifests {
            if is_vendor_dir(dir) {
                continue;
            }
            let mut cur = dir.as_str();
            let mut has_ancestor = false;
            while let Some((parent, _)) = cur.rsplit_once('/') {
                if tree.manifests.contains(parent) {
                    has_ancestor = true;
                    break;
                }
                cur = parent;
            }
            if !has_ancestor {
                expand_manifest_once(repo, head, tree, dir, &mut expanded, &mut members)?;
            }
        }
    }
    for path in paths.iter().filter(|path| {
        path.ends_with(".rs") || *path == "Cargo.toml" || path.ends_with("/Cargo.toml")
    }) {
        let Some(dir) = tree.manifest_dir_for_source(path) else {
            continue;
        };
        if members.contains(&dir) {
            continue;
        }
        let mut ancestors = Vec::new();
        let mut cur = dir.as_str();
        while let Some((parent, _)) = cur.rsplit_once('/') {
            if tree.manifests.contains(parent) {
                ancestors.push(parent.to_owned());
            }
            cur = parent;
        }
        for ancestor in ancestors.into_iter().rev() {
            expand_manifest_once(repo, head, tree, &ancestor, &mut expanded, &mut members)?;
        }
        if !members.contains(&dir) {
            expand_manifest_once(repo, head, tree, &dir, &mut expanded, &mut members)?;
        }
    }
    Ok(members)
}

/// The Cargo targets `(package, harness)` (`None` is `--lib`) and the class
/// operands each target owns across workspace crates at `head` (cas-8a5c,
/// cas-6803). Inventories every workspace package (plus any touched nearest
/// package omitted by ancestor expansion) before matching operands, so shared
/// `#[path]`/`include!` sources and untouched crates are never dropped.
pub fn class_target_operands(
    repo: &Path,
    head: &str,
    paths: &[String],
    class: &str,
) -> Result<BTreeMap<(String, Option<String>), Vec<String>>> {
    let operands: Vec<String> = class
        .split('|')
        .map(str::trim)
        .filter(|operand| !operand.is_empty())
        .map(str::to_owned)
        .collect();
    if operands.is_empty() {
        return Ok(BTreeMap::new());
    }
    let tree = delivered_tree(repo, head).context("STABILITY_DELIVERY_TREE")?;
    let workspace_manifests = workspace_manifest_dirs(repo, head, &tree, paths)?;
    if workspace_manifests.is_empty() {
        return Ok(BTreeMap::new());
    }
    let (tests, _) = inventory_for_manifests(repo, head, &tree, &workspace_manifests)?;
    let mut map: BTreeMap<(String, Option<String>), Vec<String>> = BTreeMap::new();
    for operand in &operands {
        for test in &tests {
            if filter_matches(operand, &test.identity.name) {
                let list = map.entry((test.package.clone(), test.harness.clone())).or_default();
                if !list.contains(operand) {
                    list.push(operand.clone());
                }
            }
        }
    }
    Ok(map)
}

impl Test {
    pub(in crate::factory_worker_check) fn enabled_in(&self, inventory: &super::super::Inventory) -> bool {
        if !self.feature_gated { return true; }
        let binary = self.harness.as_ref().map_or_else(|| self.package.clone(), |h| format!("{}::{h}", self.package));
        inventory.get(&binary).is_some_and(|(_, names)| names.iter().any(|name|
            name == &self.identity.name || self.parameterized && name.starts_with(&format!("{}::", self.identity.name))))
    }
}

pub fn filter_matches(filter: &str, name: &str) -> bool {
    filter.split('|').any(|union| union.split('&').all(|intersection| {
        let value = intersection.trim().trim_start_matches("test(").trim_end_matches(')');
        value.strip_prefix('=').map_or_else(|| name.contains(value), |exact| name == exact)
    }))
}

/// Only a declared, feature-dependent candidate can be absent from a
/// complete frozen inventory. Typos and empty explicit filters still fail.
pub(in crate::factory_worker_check) fn retain_required_terms(
    repo: &Path, head: &str, selection: &Selection, empty: &mut Vec<&str>,
    cache: &mut BTreeMap<String, Vec<Test>>,
) -> Result<()> {
    let tests = match cache.entry(selection.package().to_owned()) {
        std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
        std::collections::btree_map::Entry::Vacant(entry) => {
            let Selection::Test { workspace, .. } = selection else { bail!("expected a test selection") };
            let workspace = repo.join(workspace.as_deref().unwrap_or(Path::new("")));
            let (manifest, _) = super::super::package_manifest(&workspace, selection.package())?;
            let directory = manifest.strip_prefix(repo)?.parent().context("package directory")?;
            let tree = delivered_tree(repo, head).context("STABILITY_DELIVERY_TREE")?;
            let (tests, _) = inventory_for_manifests(repo, head, &tree, &BTreeSet::from([directory.to_string_lossy().into_owned()]))?;
            entry.insert(tests)
        }
    };
    empty.retain(|term| {
        let mut declarations = tests.iter().filter(|test| test.harness.as_deref() == selection.harness()
            && !test.ignored && filter_matches(term, &test.identity.name)).peekable();
        declarations.peek().is_none() || declarations.any(|test| !test.feature_gated)
    });
    Ok(())
}

/// Rust macros can turn one declaration into a module of generated cases.
/// Resolve against the tested tree, including unchanged peers in the binary.
pub(in crate::factory_worker_check) fn proves_declarations(
    repo: &Path, head: &str, package: &str, harness: Option<&str>, proof: &Proof, names: &[&str],
) -> Result<()> {
    let paths = proof.tests.iter().map(|test| test.path.clone()).collect::<Vec<_>>();
    let (tests, errors) = inventory(repo, head, &paths)?;
    if let Some((path, error)) = errors.iter().find(|(path, _)| paths.contains(path)) {
        bail!("cannot read the tests in {path}: {error}");
    }
    let mut covered = BTreeSet::new();
    for name in names {
        let mut owners = tests.iter().filter(|test| {
            let declaration = test.identity.name.as_str();
            test.package == package && test.harness.as_deref() == harness
                && (*name == declaration || test.parameterized && name.strip_prefix(declaration)
                    .and_then(|tail| tail.strip_prefix("::"))
                    .is_some_and(|case| case.split("::").all(|part| !part.is_empty())))
        });
        if let Some(test) = owners.next() {
            if owners.next().is_some() { bail!("{name} matches more than one test declaration"); }
            covered.insert(&test.identity);
        }
    }
    let unproven = proof.tests.iter().filter(|claim| !covered.contains(claim))
        .map(|claim| format!("{}::{}", claim.path, claim.name)).collect::<Vec<_>>();
    if proof.tests.is_empty() || !unproven.is_empty() {
        bail!("UNPROVEN_CHANGED_TEST: no PASS line for {}", unproven.join(", "));
    }
    Ok(())
}

pub fn selected_inputs(repo: &Path, base: &str, head: &str, selection: &Selection, package_dir: Option<&Path>) -> Result<(Vec<Test>, bool)> {
    #[cfg(any(test, feature = "test-support"))]
    CLASSIFICATIONS.set(CLASSIFICATIONS.get() + 1);
    let (package, _) = package_selector(selection.package()).context("test package")?;
    let paths = git_paths(repo, &["diff", "--name-only", "--no-renames", "-z", base, head, "--"])
        .context("STABILITY_DIFF_READ")?;
    let mut discovery = Discovery::default();
    let mut selected = Vec::new();
    let mut uncertain = false;
    for path in paths.into_iter().filter(|path| path.ends_with(".rs") && package_dir.is_none_or(|directory| Path::new(path).starts_with(directory))) {
        if let Some(crate::factory_worker_check::widened::Scope::Crate(owner)) = super::super::widened::scope(repo, &path)
            && owner != package { continue; }
        match discovery.changed(repo, base, head, std::slice::from_ref(&path)) {
            Ok(tests) => {
                let (ignored, runnable) = tests.into_iter().filter(|own| {
                    own.package == package && match selection.test_target() {
                        Some(TestTarget::AllTargets) => true,
                        Some(TestTarget::Lib) => own.harness.is_none()
                            && selection.filter().is_some_and(|filter| filter_matches(filter, &own.identity.name)),
                        Some(TestTarget::Test(harness)) => own.harness.as_deref() == Some(harness.as_str())
                            && selection.filter().is_some_and(|filter| filter_matches(filter, &own.identity.name)),
                        None => false,
                    }
                }).partition::<Vec<_>, _>(|own| own.ignored);
                for own in ignored {
                    eprintln!("Changed test {} is #[ignore]; this run skips it and records no proof for it", own.identity.name);
                }
                selected.extend(runnable);
            }
            Err(error) if error.downcast_ref::<MissingTest>().is_some() => return Err(error),
            Err(error) => {
                eprintln!("Changed-test classification uncertain for {path} ({error:#}); widening crate {package} once");
                uncertain = true;
            }
        }
    }
    Ok((selected, uncertain))
}

/// A broader selection can fail without breaking an owned test's existing
/// streak. Restore only stability, never a PASS for that failed selection.
pub fn restore_passing(cas_root: &Path, repo: &Path, head: &str,
    tests: &[Test], prior: Vec<Proof>, log: &Path) -> Result<()> {
    if prior.is_empty() || clean_head(repo).ok().as_deref() != Some(head) { return Ok(()); }
    let ansi = regex::Regex::new(r"\x1b\[[0-9;]*[A-Za-z]")?;
    let summary = regex::Regex::new(r"(?m)^ *Summary +\[[^\r\n]*\] +[0-9]+ tests? run:")?;
    let outcome = regex::Regex::new(r"^ *(\S+) +\[[^\]]*\] +\( *[0-9]+/ *[0-9]+\) +(\S+) +(\S+)$")?;
    let mut passing = tests.iter().filter(|test| !test.parameterized)
        .map(|test| test.identity.clone()).collect::<BTreeSet<_>>();
    // Every attempted repeat must positively prove the identity passed. An
    // empty/truncated log, launch failure or unrun test cannot restore proof.
    for attempt in 1..=REQUIRED_PASSES {
        let path = if attempt == 1 { log.to_path_buf() }
            else { PathBuf::from(format!("{}.repeat-{attempt}", log.display())) };
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if attempt > 1 && error.kind() == std::io::ErrorKind::NotFound => break,
            Err(_) => return Ok(()),
        };
        let text = ansi.replace_all(&text, "");
        if summary.find_iter(&text).count() != 1 { return Ok(()); }
        passing.retain(|identity| {
            let test = tests.iter().find(|test| test.identity == *identity).expect("owned identity");
            let binary = test.harness.as_ref().map_or_else(|| test.package.clone(),
                |harness| format!("{}::{harness}", test.package));
            let rows = text.lines().filter_map(|line| outcome.captures(line))
                .filter(|row| row[2] == binary && row[3] == identity.name).collect::<Vec<_>>();
            rows.len() == 1 && &rows[0][1] == "PASS"
        });
    }
    for mut proof in prior {
        proof.tests.retain(|test| passing.contains(test));
        if !proof.tests.is_empty() { super::record(cas_root, repo, head, proof)?; }
    }
    Ok(())
}

#[cfg(test)]
mod close_latency_tests {
    use super::*;

    fn commit(repo: &Path) -> String {
        git(repo, &["add", "."]).unwrap();
        git(repo, &["-c", "user.name=fixture", "-c", "user.email=fixture@example.test", "commit", "-qm", "fixture"]).unwrap();
        git(repo, &["rev-parse", "HEAD"]).unwrap()
    }

    #[test]
    fn requirements_share_inventory_across_files_cas_bc33() {
        let repo = tempfile::tempdir().unwrap();
        let repo = repo.path();
        git(repo, &["init", "-qb", "main"]).unwrap();
        std::fs::create_dir_all(repo.join("src/feature_tests")).unwrap();
        std::fs::create_dir(repo.join("src/ordinary")).unwrap();
        std::fs::create_dir_all(repo.join("src/ui/factory/app_tests/app/delivery_evidence")).unwrap();
        std::fs::create_dir_all(repo.join("tests/factory_app")).unwrap();
        std::fs::write(repo.join("Cargo.toml"), "[package]\nname='fixture'\nversion='0.1.0'\n").unwrap();
        std::fs::write(
            repo.join("src/lib.rs"),
            "mod direct;\nmod ui;\nmod ordinary;\n#[cfg(test)]\n#[path = \"feature_tests/tests.rs\"]\nmod tests;\n",
        ).unwrap();
        std::fs::write(repo.join("src/feature_tests/tests.rs"), "mod cases;\n").unwrap();
        std::fs::write(repo.join("src/ordinary.rs"), "mod cases;\n").unwrap();
        for (path, source) in [
            ("src/ui.rs", "mod factory;"),
            ("src/ui/factory.rs", "#[path = \"factory/app_tests/app.rs\"] mod app;"),
            ("src/ui/factory/app_tests/app.rs", "#[path = \"app/delivery_evidence.rs\"] mod delivery_evidence;"),
            ("src/ui/factory/app_tests/app/delivery_evidence.rs", "#[cfg(test)] #[path = \"delivery_evidence/tests.rs\"] mod tests;"),
            ("src/ui/factory/app_tests/app/delivery_evidence/tests.rs", r##"
                #[cfg(target_os = "linux")]
                include!("../../../../../../tests/factory_app/delivery_evidence.rs");
                std::include!(r#"../../../../../../tests/factory_app/wrapper.rs"#);
            "##),
            ("tests/factory_app/wrapper.rs", r#"core::include!("ung\x61ted.rs");"#),
        ] {
            std::fs::write(repo.join(path), source).unwrap();
        }
        let cases = [
            ("src/direct.rs", "direct::sample"),
            ("src/feature_tests/cases.rs", "tests::cases::sample"),
            ("src/ordinary/cases.rs", "ordinary::cases::sample"),
            ("tests/factory_app/delivery_evidence.rs", "ui::factory::app::delivery_evidence::tests::cas_f439_contained_deliveries_await_worker_close"),
            ("tests/factory_app/ungated.rs", "ui::factory::app::delivery_evidence::tests::ungated"),
        ];
        let paths: Vec<String> = cases.map(|(path, _)| path.to_owned()).into();
        let revision = |value| {
            for (path, name) in cases {
                let (_, name) = name.rsplit_once("::").unwrap();
                std::fs::write(repo.join(path), format!("#[test] fn {name}() {{ assert_eq!({value}, {value}); }}\n")).unwrap();
            }
            commit(repo)
        };
        let base = revision(1);
        let head = revision(2);
        let ranges = [(base.clone(), head.clone())];
        INVENTORY_BUILDS.set(0);
        let (tests, widened) = super::super::requirements(repo, &head, &base, &paths, Some(&ranges)).unwrap();
        assert_eq!(tests, cases.map(|(path, name)| Identity::exact(path, name)));
        assert!(widened.is_empty());
        assert!(INVENTORY_BUILDS.get() <= 2, "inventory builds: {}", INVENTORY_BUILDS.get());

        let selection = Selection::Test {
            package: "fixture".into(),
            target: TestTarget::Lib,
            filter: Some("test()".into()),
            workspace: None,
        };
        INVENTORY_BUILDS.set(0);
        let (selected, uncertain) = selected_inputs(repo, &base, &head, &selection, None).unwrap();
        assert_eq!(INVENTORY_BUILDS.get(), 2);
        assert!(!uncertain);
        assert_eq!(selected.into_iter().map(|test| test.identity).collect::<Vec<_>>(), tests);

        let included = changed(repo, &base, &head, &paths[3..]).unwrap();
        assert!(included.iter().all(|test| test.package == "fixture" && test.harness.is_none()));
        assert_eq!(platform_gates(repo, &head, &tests).unwrap(),
            BTreeMap::from([(tests[3].clone(), BTreeSet::from(["linux".to_owned()]))]));

        let orphan = "tests/factory_app/orphan.rs";
        std::fs::write(repo.join(orphan), "#[test] fn orphan() {}").unwrap();
        let orphan_head = commit(repo);
        let error = super::super::requirements(repo, &orphan_head, &head, &[orphan.to_owned()], None).unwrap_err();
        assert!(error.downcast_ref::<MissingTest>().is_some(), "{error:#}");
        let error = selected_inputs(repo, &head, &orphan_head, &selection, None).err().expect("orphan refused");
        assert!(error.downcast_ref::<MissingTest>().is_some(), "{error:#}");

        std::fs::write(repo.join("src/ordinary.rs"), r#"mod cases; include!("../../outside.rs");"#).unwrap();
        let uncertain_head = revision(3);
        let (selected, uncertain) = selected_inputs(repo, &orphan_head, &uncertain_head, &selection, None).unwrap();
        assert!(uncertain);
        assert_eq!(selected.into_iter().map(|test| test.identity).collect::<Vec<_>>(), tests);

        std::fs::write(repo.join("src/lib.rs"), r#"include!("../../outside.rs");"#).unwrap();
        let escape_head = commit(repo);
        let error = changed(repo, &orphan_head, &escape_head, &["src/lib.rs".to_owned()]).err().expect("repo escape refused");
        assert!(error.to_string().contains("STABILITY_SOURCE_PATH"), "{error:#}");
    }

}
