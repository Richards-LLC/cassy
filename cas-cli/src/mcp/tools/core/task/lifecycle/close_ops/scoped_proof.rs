//! Scoped proof targets: the source modules a delivery changes, the test
//! targets that cover them, scoped-proof receipts, and blast-radius coverage.

use super::*;

/// A changed Rust source file as a crate-relative module path:
/// `cas-cli/src/cli/integrate/fs.rs` is crate `cas-cli`, path `cli::integrate::fs`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct SourceModule {
    pub(super) crate_dir: String,
    pub(super) segments: Vec<String>,
    /// Actual parent module of a mounted sibling test; display stays physical.
    pub(super) test_parent: Option<Vec<String>>,
    /// Distinct mounting files when no single parent alias can be trusted.
    pub(super) ambiguous_test_parents: Vec<String>,
}

impl SourceModule {
    pub(super) fn display(&self) -> String {
        self.segments.join("::")
    }

    /// Names a proof target may use for this module's crate before its
    /// crate-relative path: the directory, its Rust identifier, `crate`, and the
    /// package name for `*-cli` directories (`cas-cli` is package `cas`).
    pub(super) fn crate_aliases(&self) -> Vec<String> {
        let mut aliases = vec![
            "crate".to_string(),
            self.crate_dir.clone(),
            self.crate_dir.replace('-', "_"),
        ];
        if let Some(package) = self.crate_dir.strip_suffix("-cli") {
            aliases.push(package.to_string());
        }
        aliases
    }
}

/// Split one proof-target token into lowercase module-path segments. Accepts
/// `a::b`, `a/b`, and file paths such as `cas-cli/src/a/b.rs` or `src/a/mod.rs`.
pub(super) fn proof_target_segments(token: &str) -> Vec<String> {
    let token = token.trim().to_ascii_lowercase().replace('\\', "/");
    let token = match token.split_once("/src/") {
        Some((_, source)) => source.to_string(),
        None => token.strip_prefix("src/").unwrap_or(&token).to_string(),
    };
    let token = token.strip_suffix(".rs").unwrap_or(&token);
    let token = token.strip_suffix("/mod").unwrap_or(token);
    token
        .replace('/', "::")
        .split("::")
        .filter(|segment| !segment.is_empty())
        .map(str::to_string)
        .collect()
}

/// A proof target covers a module when one of its tokens (command-shaped
/// targets such as `cas --lib rules` or `test(=a::b)` are split into tokens)
/// names the module, an ancestor of it, or a tail of its path:
///
/// * ancestor or equal: `cli::integrate` covers `cli::integrate::fs`;
/// * a full path continued into the file: `cli::integrate::fs::tests`;
/// * a bare or qualified leaf: `fs` and `integrate::fs` cover
///   `cli::integrate::fs`, but `fs::tests` does not, because a leaf followed
///   by more segments names some other module just as plausibly.
///
/// Either form may carry a crate prefix (`cas::cli::integrate`). Unrelated
/// modules never match by substring: `violet_retirement` does not cover `violet`.
/// A sibling test file also accepts its confirmed parent module as an alias.
pub(super) fn proof_target_matches_module(target: &str, module: &SourceModule) -> bool {
    let paths: Vec<Vec<String>> = std::iter::once(&module.segments)
        .chain(module.test_parent.iter())
        .map(|path| {
            path.iter()
                .map(|segment| segment.to_ascii_lowercase())
                .collect()
        })
        .collect();
    if module.segments.is_empty() {
        return false;
    }
    let aliases = module.crate_aliases();
    target
        .split(|c: char| c.is_whitespace() || "()=,'\"`".contains(c))
        .filter(|token| !token.is_empty() && !token.starts_with('-'))
        .any(|token| {
            let segments = proof_target_segments(token);
            let mut candidates = vec![segments.as_slice()];
            if segments.len() > 1 && aliases.iter().any(|alias| *alias == segments[0]) {
                candidates.push(&segments[1..]);
            }
            candidates.into_iter().any(|segments| {
                !segments.is_empty()
                    && paths.iter().any(|path| {
                        path.starts_with(segments)
                            || segments.starts_with(path)
                            || (1..path.len()).any(|start| segments == &path[start..])
                    })
            })
        })
}

fn scoped_proof_rust_files(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    let Ok(entries) = std::fs::read_dir(root) else {
        return files;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            files.extend(scoped_proof_rust_files(&path));
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
    files
}

fn scoped_proof_manifest_document(repo: &std::path::Path) -> Option<toml::Value> {
    let manifest = std::fs::read_to_string(repo.join("cas-cli/Cargo.toml")).ok()?;
    toml::from_str::<toml::Value>(&manifest).ok()
}

fn scoped_proof_manifest_test_target(repo: &std::path::Path, path: &str) -> Option<String> {
    let relative = path.strip_prefix("cas-cli/").unwrap_or(path);
    let document = scoped_proof_manifest_document(repo)?;
    document
        .get("test")
        .and_then(toml::Value::as_array)
        .and_then(|tests| {
            tests.iter().find_map(|test| {
                let test_path = test.get("path").and_then(toml::Value::as_str)?;
                (std::path::Path::new(test_path) == std::path::Path::new(relative))
                    .then(|| test.get("name").and_then(toml::Value::as_str))
                    .flatten()
                    .map(str::to_string)
            })
        })
}

fn scoped_proof_cargo_test_target_exists(repo: &std::path::Path, target: &str) -> bool {
    let tests_root = repo.join("cas-cli/tests");
    let document = scoped_proof_manifest_document(repo);
    let auto_targets_enabled = document
        .as_ref()
        .and_then(|document| document.get("package"))
        .and_then(toml::Value::as_table)
        .and_then(|package| package.get("autotests"))
        .and_then(toml::Value::as_bool)
        .is_none_or(|enabled| enabled);
    if auto_targets_enabled
        && (tests_root.join(format!("{target}.rs")).is_file()
            || tests_root.join(target).join("main.rs").is_file())
    {
        return true;
    }

    let Some(document) = document else {
        return false;
    };
    document
        .get("test")
        .and_then(toml::Value::as_array)
        .is_some_and(|tests| {
            tests.iter().any(|test| {
                let Some(name) = test.get("name").and_then(toml::Value::as_str) else {
                    return false;
                };
                if name != target {
                    return false;
                }
                test.get("path")
                    .and_then(toml::Value::as_str)
                    .map_or_else(
                        || {
                            tests_root.join(format!("{target}.rs")).is_file()
                                || tests_root.join(target).join("main.rs").is_file()
                        },
                        |path| repo.join("cas-cli").join(path).is_file(),
                    )
            })
        })
}

/// Use the checkout's authoritative original-stem -> configured harness map.
/// This is inspection only; no Cargo process runs at close.
pub(super) fn scoped_proof_test_inventory(
    repo: &std::path::Path,
) -> std::collections::BTreeMap<String, String> {
    let helper = repo.join("scripts/cas-test-targets.py");
    if !helper.is_file() {
        return Default::default();
    }
    let package = repo.join("cas-cli");
    let output = crate::bounded_process::Command::new("python3")
        .arg(&helper)
        .arg(&package)
        .arg("--check")
        .output();
    if !output.is_ok_and(|output| output.status.success()) {
        return Default::default();
    }
    let Ok(output) = crate::bounded_process::Command::new("python3")
        .arg(helper)
        .arg(package)
        .output()
    else {
        return Default::default();
    };
    if !output.status.success() {
        return Default::default();
    }
    let safe_name = |value: &str| {
        !value.is_empty()
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let (stem, target) = line.split_once('|')?;
            (safe_name(stem) && safe_name(target)).then(|| (stem.to_string(), target.to_string()))
        })
        .collect()
}

pub(super) fn canonical_scoped_proof_targets(
    repo: &std::path::Path,
    targets: Vec<String>,
) -> Option<Vec<String>> {
    let inventory = scoped_proof_test_inventory(repo);
    let mut canonical = std::collections::BTreeSet::new();
    for target in targets {
        let target = if scoped_proof_cargo_test_target_exists(repo, &target) {
            target
        } else {
            inventory.get(&target)?.clone()
        };
        if !scoped_proof_cargo_test_target_exists(repo, &target) {
            return None;
        }
        canonical.insert(target);
    }
    Some(canonical.into_iter().collect())
}

pub(super) fn scoped_proof_test_target(repo: &std::path::Path, path: &str) -> Option<String> {
    let relative = path.strip_prefix("cas-cli/tests/")?;
    if let Some(target) = scoped_proof_manifest_test_target(repo, path) {
        return scoped_proof_cargo_test_target_exists(repo, &target).then_some(target);
    }
    let directory = relative.split('/').next()?;
    if !relative.contains('/') {
        let target = std::path::Path::new(relative)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(str::to_string)?;
        return scoped_proof_cargo_test_target_exists(repo, &target).then_some(target);
    }

    // Prefer the conventional root (`mcp_tools_test/task/...` belongs to
    // `mcp_tools_test.rs`) before inspecting declarations. This is the same
    // ownership rule as the shell proof checker and avoids decoy strings in a
    // different integration binary claiming a nested module.
    let root = repo.join("cas-cli/tests");
    if scoped_proof_cargo_test_target_exists(repo, directory) {
        return Some(directory.to_string());
    }
    for candidate in scoped_proof_rust_files(&root) {
        if candidate.parent() != Some(root.as_path()) {
            continue;
        }
        let Ok(body) = std::fs::read_to_string(&candidate) else {
            continue;
        };
        let declared_module = body.lines().any(|line| {
            let trimmed = line.trim();
            trimmed == format!("mod {directory};")
                || (trimmed.starts_with("#[path = \"")
                    && trimmed.contains(&format!("{directory}/"))
                    && trimmed.ends_with("\"]"))
        });
        if declared_module
            && let Some(target) = candidate
                .file_stem()
                .and_then(|stem| stem.to_str())
                .filter(|target| scoped_proof_cargo_test_target_exists(repo, target))
        {
            return Some(target.to_string());
        }
    }
    None
}

fn scoped_proof_source_module_path(path: &str) -> Option<String> {
    let relative = path.strip_prefix("cas-cli/src/")?.strip_suffix(".rs")?;
    let relative = relative.strip_suffix("/mod").unwrap_or(relative);
    Some(relative.replace('/', "::"))
}

fn scoped_proof_source_symbols(body: &str) -> Vec<String> {
    let mut symbols = std::collections::BTreeSet::new();
    for line in body.lines() {
        let Some(mut declaration) = line.trim_start().strip_prefix("pub") else {
            continue;
        };
        declaration = declaration.trim_start();
        if declaration.starts_with('(')
            && let Some(end) = declaration.find(')')
        {
            declaration = declaration[end + 1..].trim_start();
        }
        if let Some(rest) = declaration.strip_prefix("async ") {
            declaration = rest;
        }
        let Some(rest) = declaration.strip_prefix("fn ") else {
            let Some(rest) = declaration
                .strip_prefix("struct ")
                .or_else(|| declaration.strip_prefix("enum "))
                .or_else(|| declaration.strip_prefix("const "))
                .or_else(|| declaration.strip_prefix("type "))
            else {
                continue;
            };
            if let Some(symbol) = rest
                .split(|character: char| {
                    !character.is_ascii_alphanumeric() && character != '_'
                })
                .next()
                && !symbol.is_empty()
            {
                symbols.insert(symbol.to_string());
            }
            continue;
        };
        if let Some(symbol) = rest
            .split(|character: char| !character.is_ascii_alphanumeric() && character != '_')
            .next()
            && !symbol.is_empty()
        {
            symbols.insert(symbol.to_string());
        }
    }
    symbols.into_iter().collect()
}

fn scoped_proof_token_reference(line: &str, reference: &str) -> bool {
    line.match_indices(reference).any(|(index, _)| {
        let before = line[..index].chars().next_back();
        let after = line[index + reference.len()..].chars().next();
        let boundary = |character: char| {
            !character.is_ascii_alphanumeric() && character != '_'
        };
        let before_is_boundary = before.is_none_or(boundary);
        let after_is_boundary = if reference.ends_with("::") {
            after.is_some_and(|character| character.is_ascii_alphanumeric() || character == '_')
        } else {
            after.is_none_or(boundary)
        };
        before_is_boundary && after_is_boundary
    })
}

fn scoped_proof_path_reference(body: &str, module_path: &str, source_path: &str) -> bool {
    body.lines().any(|line| {
        let trimmed = line.trim_start();
        if trimmed.starts_with('/') || trimmed.starts_with('*') {
            return false;
        }
        let module_import = (trimmed.starts_with("use ") || trimmed.starts_with("pub use "))
            && scoped_proof_token_reference(trimmed, module_path);
        let qualified_module =
            scoped_proof_token_reference(trimmed, &format!("{module_path}::"));
        module_import
            || qualified_module
            || ((trimmed.contains("include_str!")
                || trimmed.contains("include_bytes!")
                || trimmed.contains("Path")
                || trimmed.contains("read_to_string"))
                && trimmed.contains(source_path))
    })
}

fn scoped_proof_symbol_reference(body: &str, qualified_symbol: &str) -> bool {
    body.lines().any(|line| {
        let trimmed = line.trim_start();
        if trimmed.starts_with('/') || trimmed.starts_with('*') {
            return false;
        }
        scoped_proof_token_reference(trimmed, qualified_symbol)
    })
}

fn scoped_proof_builtin_path(path: &str) -> bool {
    path.starts_with("cas-cli/src/builtins/skills/")
        || path.starts_with("cas-cli/src/builtins/agents/")
        || path.contains("/skills/") && path.starts_with("cas-cli/src/builtins/")
        || path.contains("/agents/") && path.starts_with("cas-cli/src/builtins/")
}

fn add_scoped_proof_target(targets: &mut std::collections::BTreeSet<String>, target: String) {
    if !target.is_empty() {
        targets.insert(target);
    }
}

/// Legacy in-process target resolver for repository fixtures that do not carry
/// the committed surface checker. Real closes use the checker-backed wrapper
/// below so the suggested command cannot drift from the proof guard.
pub(super) fn legacy_required_scoped_proof_targets(
    repo: &std::path::Path,
    changed_paths: &[String],
) -> Vec<String> {
    let tests_root = repo.join("cas-cli/tests");
    let test_files = scoped_proof_rust_files(&tests_root);
    let mut targets = std::collections::BTreeSet::new();
    let inventory = scoped_proof_test_inventory(repo);
    if repo.join("scripts/cas-test-targets.py").is_file() && inventory.is_empty() {
        // An invalid explicit inventory cannot erase proof coverage. Require
        // every configured harness instead of inventing obsolete suite names.
        return scoped_proof_manifest_document(repo)
            .and_then(|document| {
                document
                    .get("test")
                    .and_then(toml::Value::as_array)
                    .cloned()
            })
            .unwrap_or_default()
            .iter()
            .filter_map(|test| test.get("name").and_then(toml::Value::as_str))
            .filter(|target| scoped_proof_cargo_test_target_exists(repo, target))
            .map(str::to_string)
            .collect();
    }
    let target_for_path = |path: &str| {
        let stem = path
            .strip_prefix("cas-cli/tests/")?
            .split('/')
            .next()?
            .trim_end_matches(".rs");
        inventory
            .get(stem)
            .filter(|target| scoped_proof_cargo_test_target_exists(repo, target))
            .cloned()
            .or_else(|| scoped_proof_test_target(repo, path))
    };

    for path in changed_paths {
        let normalized = path.replace('\\', "/");
        if normalized.starts_with("cas-cli/tests/") {
            if let Some(target) = target_for_path(&normalized) {
                add_scoped_proof_target(&mut targets, target);
            }
            add_scoped_proof_target(&mut targets, "builtin_archive_portability_test".to_string());
        }
        if normalized.starts_with("cas-cli/src/hooks/")
            || normalized.starts_with("cas-cli/src/cli/hook/")
            || normalized == ".codex/hooks.json"
        {
            add_scoped_proof_target(&mut targets, "hook_schema".to_string());
        }
        if !normalized.ends_with(".rs") || !normalized.starts_with("cas-cli/src/") {
            continue;
        }
        let Some(module_path) = scoped_proof_source_module_path(&normalized) else {
            continue;
        };
        let source_file = repo.join(&normalized);
        let Ok(source_body) = std::fs::read_to_string(&source_file) else {
            continue;
        };
        let symbols = scoped_proof_source_symbols(&source_body);
        for test_file in &test_files {
            let Ok(test_body) = std::fs::read_to_string(test_file) else {
                continue;
            };
            let path_reference = scoped_proof_path_reference(&test_body, &module_path, &normalized);
            let symbol_reference = symbols.iter().any(|symbol| {
                let symbol = symbol.strip_prefix("factory_").unwrap_or(symbol);
                scoped_proof_symbol_reference(&test_body, &format!("{module_path}::{symbol}"))
            });
            if !(path_reference || symbol_reference) {
                continue;
            }
            let Some(test_path) = test_file
                .strip_prefix(repo)
                .ok()
                .and_then(|path| path.to_str())
            else {
                continue;
            };
            if let Some(target) = target_for_path(test_path) {
                add_scoped_proof_target(&mut targets, target);
            }
        }
        if scoped_proof_builtin_path(&normalized) {
            add_scoped_proof_target(&mut targets, "builtin_flavor_drift_test".to_string());
            add_scoped_proof_target(&mut targets, "agent_definition_contract_test".to_string());
            add_scoped_proof_target(&mut targets, "factory_codex_skill_guardrails".to_string());
            for test_file in &test_files {
                let Some(name) = test_file.file_name().and_then(|name| name.to_str()) else {
                    continue;
                };
                if name.starts_with("builtin_") {
                    add_scoped_proof_target(&mut targets, name.trim_end_matches(".rs").to_string());
                }
            }
        }
    }
    targets
        .into_iter()
        .map(|target| inventory.get(&target).cloned().unwrap_or(target))
        .filter(|target| scoped_proof_cargo_test_target_exists(repo, target))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Ask the committed surface checker for the same integration-target mapping
/// used by `scripts/run-scoped-tests.sh`. The close gate used to carry a
/// second Rust implementation of that mapping; it drifted from the checker
/// and suggested an eight-target command for a diff the checker required to
/// run with eleven targets. Keep the small in-process resolver as a fixture
/// fallback for unit tests that intentionally build a repository without the
/// project scripts, but all real repository closes use the checker as the
/// authority.
#[derive(Debug, Default)]
pub(super) struct ScopedProofTargetCache {
    pub(super) entries: std::collections::HashMap<ScopedProofTargetCacheKey, Result<Vec<String>, String>>,
}

#[derive(Debug, Hash, PartialEq, Eq)]
pub(super) struct ScopedProofTargetCacheKey {
    pub(super) proof_repo: std::path::PathBuf,
    pub(super) target_repo: std::path::PathBuf,
    pub(super) changed_paths: Vec<String>,
}

fn scoped_proof_changed_path_set(changed_paths: &[String]) -> Vec<String> {
    let mut paths = changed_paths
        .iter()
        .map(|path| path.replace('\\', "/"))
        .collect::<Vec<_>>();
    paths.sort();
    paths.dedup();
    paths
}

fn proof_repo_is_git_worktree(repo: &std::path::Path) -> bool {
    crate::bounded_process::Command::new("git")
        .args(["rev-parse", "--is-inside-work-tree"])
        .current_dir(repo)
        .output()
        .is_ok_and(|output| output.status.success() && output.stdout == b"true\n")
}

/// cas-74cb: one surface-checker run may take no longer than this. The
/// checker walks every changed path; for cas-f0c7's 1228-path epic range it
/// ran 38 s, and the close spawned it twice with no bound, so the MCP call
/// exceeded its 55 s deadline with an unknown mutation outcome.
const SCOPED_SURFACE_CHECK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// `Err` only when the checker ran past its bound: the close refuses rather
/// than guess the required targets. Any other checker failure keeps the
/// established in-process fallback.
pub(super) fn required_scoped_proof_targets(
    proof_repo: &std::path::Path,
    target_repo: &std::path::Path,
    changed_paths: &[String],
    cache: &mut ScopedProofTargetCache,
) -> Result<Vec<String>, String> {
    let normalized_paths = scoped_proof_changed_path_set(changed_paths);
    let key = ScopedProofTargetCacheKey {
        proof_repo: proof_repo.to_path_buf(),
        target_repo: target_repo.to_path_buf(),
        changed_paths: normalized_paths.clone(),
    };
    if let Some(targets) = cache.entries.get(&key) {
        return targets.clone();
    }

    let targets = resolve_scoped_proof_targets_without_cache(
        proof_repo,
        target_repo,
        &normalized_paths,
        SCOPED_SURFACE_CHECK_TIMEOUT,
    );
    cache.entries.insert(key, targets.clone());
    targets
}

/// Run the surface checker under a deadline. Its process group is reaped on
/// timeout, so a stuck checker cannot outlive the close (cas-74cb).
fn run_scoped_surface_checker(
    command: &mut crate::bounded_process::Command,
    stdin: std::process::Stdio,
    timeout: std::time::Duration,
) -> Result<std::process::Output, crate::bounded_process::BoundedCommandError> {
    crate::bounded_process::run_command_with_stdin(
        command,
        crate::bounded_process::Deadline::after(timeout),
        timeout,
        stdin,
    )
}

pub(super) fn resolve_scoped_proof_targets_without_cache(
    proof_repo: &std::path::Path,
    target_repo: &std::path::Path,
    changed_paths: &[String],
    timeout: std::time::Duration,
) -> Result<Vec<String>, String> {
    // The worker checkout owns the delivery diff, while the task's target
    // repository is the durable location for project tooling. Keep the
    // checker path tied to the declared target so an installed Cassy binary
    // does not reach back into its build checkout; run it from the worker
    // checkout so its relative source/test lookups describe that diff.
    let checker = target_repo.join("scripts/check-scoped-test-surface.sh");
    // The checker is an inspection helper, not a substitute for repository
    // resolution. In-process fallback is the safe path for lightweight
    // stores, installed binaries without a checkout, and any checker failure.
    if proof_repo_is_git_worktree(proof_repo) && checker.is_file() {
        // A file, not a pipe, carries the path list: writing a large request
        // cannot block, and the bounded runner owns the whole lifetime.
        let input = tempfile::tempfile().ok().and_then(|mut input| {
            use std::io::{Seek, Write};
            if !changed_paths.is_empty() {
                writeln!(input, "{}", changed_paths.join("\n")).ok()?;
            }
            input.rewind().ok()?;
            Some(input)
        });
        if let Some(input) = input {
            let mut command = crate::bounded_process::Command::new("bash");
            command
                .arg(&checker)
                .args([
                    "--resolve-targets",
                    "--base",
                    "HEAD",
                    "--paths-from-stdin",
                    "--",
                ])
                .current_dir(proof_repo);
            match run_scoped_surface_checker(&mut command, std::process::Stdio::from(input), timeout) {
                Ok(output) if output.status.success() => {
                    if let Some(canonical) =
                        parse_scoped_proof_target_args(&String::from_utf8_lossy(&output.stdout))
                            .and_then(|targets| canonical_scoped_proof_targets(proof_repo, targets))
                    {
                        return Ok(canonical);
                    }
                }
                Ok(_) | Err(crate::bounded_process::BoundedCommandError::Io) => {}
                Err(crate::bounded_process::BoundedCommandError::TimedOut) => {
                    tracing::warn!(
                        checker = %checker.display(),
                        changed_paths = changed_paths.len(),
                        timeout_secs = timeout.as_secs_f64(),
                        "cas-74cb: scoped-proof surface checker exceeded its bound"
                    );
                    return Err(format!(
                        "SCOPED PROOF SURFACE UNRESOLVED: `{}` did not finish within {:.0}s for {} changed path(s), so the close refused rather than guess which proof targets this diff requires. Retry once the host is less loaded, or close a narrower delivery.",
                        checker.display(),
                        timeout.as_secs_f64(),
                        changed_paths.len(),
                    ));
                }
            }
        }
    }

    Ok(legacy_required_scoped_proof_targets(proof_repo, changed_paths))
}

/// The `--test` targets on the checker's `SCOPED_PROOF_TARGET_ARGS:` line.
pub(super) fn parse_scoped_proof_target_args(stdout: &str) -> Option<Vec<String>> {
    let line = stdout
        .lines()
        .find(|line| line.starts_with("SCOPED_PROOF_TARGET_ARGS:"))?;
    let mut targets = Vec::new();
    let mut tokens = line.split_whitespace().skip(1);
    while let Some(token) = tokens.next() {
        if token == "--test"
            && let Some(target) = tokens.next()
        {
            targets.push(target.to_string());
        }
    }
    Some(targets)
}

/// cas-0db7: the `--test` targets `run-scoped-tests.sh --proof` will itself
/// require when run with this base. `--proof` validation hands the committed
/// surface checker the whole `merge-base(base, HEAD)..HEAD` diff, while the
/// gate resolves only the task's attributed paths. When a neighbour's commit
/// sits in that range (a skill or hook edit, say), the proof needs more
/// targets than the gate's own list, and a refusal that suggested only the
/// gate's list sent the closer into a full run that then failed as
/// "SCOPED PROOF INCOMPLETE". Same checker, same arguments as `--proof`.
pub(super) fn proof_validation_targets(
    proof_repo: &std::path::Path,
    target_repo: &std::path::Path,
    base: Option<&str>,
) -> Option<Vec<String>> {
    proof_validation_targets_within(proof_repo, target_repo, base, SCOPED_SURFACE_CHECK_TIMEOUT)
}

/// The suggestion is advisory: past its bound it adds nothing (cas-74cb).
pub(super) fn proof_validation_targets_within(
    proof_repo: &std::path::Path,
    target_repo: &std::path::Path,
    base: Option<&str>,
    timeout: std::time::Duration,
) -> Option<Vec<String>> {
    let checker = target_repo.join("scripts/check-scoped-test-surface.sh");
    if !proof_repo_is_git_worktree(proof_repo) || !checker.is_file() {
        return None;
    }
    let mut command = crate::bounded_process::Command::new("bash");
    command.arg(&checker).arg("--resolve-targets");
    if let Some(base) = base {
        command.args(["--base", base]);
    }
    command.arg("--").current_dir(proof_repo);
    let output = run_scoped_surface_checker(&mut command, std::process::Stdio::null(), timeout).ok()?;
    if !output.status.success() {
        return None;
    }
    canonical_scoped_proof_targets(
        proof_repo,
        parse_scoped_proof_target_args(&String::from_utf8_lossy(&output.stdout))?,
    )
}

/// cas-0db7: the command a scoped-proof refusal suggests. Its `--test` list
/// is the gate's required targets plus every target `--proof` validation will
/// require for the same base, so running it exactly as printed passes both.
pub(super) fn suggested_scoped_proof_command(
    required_targets: &[String],
    proof_repo: &std::path::Path,
    target_repo: &std::path::Path,
    base: Option<&str>,
) -> String {
    // A persisted requirement or older caller may still name source suites.
    // Resolve those against the delivered checkout before printing Cargo flags.
    let Some(mut targets) = canonical_scoped_proof_targets(proof_repo, required_targets.to_vec())
    else {
        return "SCOPED PROOF SURFACE UNRESOLVED: required integration suites cannot be mapped to existing Cargo test targets; repair the checkout's test inventory before requesting a proof".to_string();
    };
    for target in proof_validation_targets(proof_repo, target_repo, base).unwrap_or_default() {
        if !targets.contains(&target) {
            targets.push(target);
        }
    }
    scoped_proof_command(&targets, base)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ScopedProofReceipt {
    pub(super) targets: String,
    pub(super) base: Option<String>,
    /// The tip the proof ran at, when the runner recorded it (cas-a9a1).
    pub(super) head: Option<String>,
}

pub(super) fn scoped_proof_receipt_field(line: &str, field: &str) -> Option<String> {
    let lower = line.to_ascii_lowercase();
    let start = lower.find(&field.to_ascii_lowercase())? + field.len();
    let value = line[start..].split_whitespace().next()?;
    let value = value.trim_matches(|character: char| ",;)]}".contains(character));
    (!value.is_empty()).then(|| value.to_string())
}

pub(super) fn scoped_proof_note_receipt(notes: &str) -> Option<ScopedProofReceipt> {
    // A later proof note may supersede an earlier partial receipt after a
    // supervisor expands the required target set. Keep the latest passing
    // receipt so close does not revalidate stale scope forever.
    notes
        .lines()
        .filter_map(|line| {
            if let Some(receipt) = scoped_proof_receipt_file(line) {
                return Some(receipt);
            }
            let lower = line.to_ascii_lowercase();
            if !lower.contains("scoped_proof") || !lower.contains("result=pass") {
                return None;
            }
            // cas-2664: `run-scoped-tests.sh --proof` prints two passing
            // lines: the surface checker's `targets=` line and its own
            // `command=… result=PASS base=… head=…` line. Accept either; the
            // command's `--test` arguments name the targets it ran, and the
            // script prints it only after surface validation passed.
            let targets = line
                .split_once("targets=")
                .or_else(|| line.split_once("command="))?
                .1;
            let targets = targets
                .split_once("result=")
                .map_or(targets, |(value, _)| value);
            let targets = targets
                .split_once("base=")
                .map_or(targets, |(value, _)| value);
            let targets = targets.trim().to_string();
            let base = ["SCOPED_PROOF_BASE=", "base_sha=", "base="]
                .into_iter()
                .find_map(|field| scoped_proof_receipt_field(line, field));
            let head = ["head_sha=", "head="]
                .into_iter()
                .find_map(|field| scoped_proof_receipt_field(line, field));
            Some(ScopedProofReceipt {
                targets,
                base,
                head,
            })
        })
        .last()
}

/// cas-2664: a receipt for many targets is longer than one task note allows,
/// so a note may cite the file `run-scoped-tests.sh --proof` writes instead:
/// `SCOPED_PROOF_RECEIPT: id=sp-<sha256> path=<file>`. The file is accepted
/// only when its `receipt_id` matches the cited id and the SHA-256 of its
/// payload, so an edited file or a mismatched citation proves nothing.
fn scoped_proof_receipt_file(line: &str) -> Option<ScopedProofReceipt> {
    use sha2::Digest;

    let rest = &line[line.find("SCOPED_PROOF_RECEIPT:")? + "SCOPED_PROOF_RECEIPT:".len()..];
    let cited_id = scoped_proof_receipt_field(rest, "id=")?;
    let path = scoped_proof_receipt_field(rest, "path=")?;
    let content = std::fs::read_to_string(&path).ok()?;
    let id_line_start = content.find("\nreceipt_id=")? + 1;
    let payload = &content[..id_line_start];
    let file_id = content[id_line_start + "receipt_id=".len()..].lines().next()?.trim();
    let digest = sha2::Sha256::digest(payload.as_bytes());
    let computed = format!(
        "sp-{}",
        digest.iter().map(|byte| format!("{byte:02x}")).collect::<String>()
    );
    if file_id != cited_id || computed != cited_id {
        return None;
    }
    let field = |name: &str| {
        payload
            .lines()
            .find_map(|entry| entry.strip_prefix(name))
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    if field("result=").as_deref() != Some("PASS") {
        return None;
    }
    Some(ScopedProofReceipt {
        targets: field("targets=")?,
        base: field("base_sha="),
        head: field("head_sha="),
    })
}

fn scoped_proof_note_targets(notes: &str) -> Option<String> {
    scoped_proof_note_receipt(notes).map(|receipt| receipt.targets)
}

pub(super) fn scoped_proof_note_base(notes: &str) -> Option<String> {
    scoped_proof_note_receipt(notes).and_then(|receipt| receipt.base)
}

pub(super) fn scoped_proof_note_head(notes: &str) -> Option<String> {
    scoped_proof_note_receipt(notes).and_then(|receipt| receipt.head)
}

pub(super) fn scoped_proof_base_matches(proof_repo: &std::path::Path, actual: &str, expected: &str) -> bool {
    if actual == expected {
        return true;
    }
    if actual.len() < 4
        || actual.len() > 40
        || !actual.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return false;
    }
    let Ok(output) = crate::bounded_process::Command::new("git")
        .args(["rev-parse", "--verify", "--quiet", &format!("{actual}^{{commit}}")])
        .current_dir(proof_repo)
        .output()
    else {
        return false;
    };
    output.status.success() && String::from_utf8_lossy(&output.stdout).trim() == expected
}

pub(super) fn scoped_proof_note_covers(notes: &str, required_targets: &[String]) -> Vec<String> {
    let Some(receipt) = scoped_proof_note_targets(notes) else {
        return required_targets.to_vec();
    };
    let normalized = receipt.to_ascii_lowercase();
    required_targets
        .iter()
        .filter(|target| {
            let target = target.to_ascii_lowercase();
            !normalized
                .split(|character: char| !character.is_ascii_alphanumeric() && character != '_')
                .any(|token| token == target)
        })
        .cloned()
        .collect()
}

pub(super) fn scoped_proof_command(required_targets: &[String], base: Option<&str>) -> String {
    let prefix = base
        .map(|base| format!("SCOPED_PROOF_BASE={base} "))
        .unwrap_or_default();
    format!(
        "{prefix}scripts/run-scoped-tests.sh --proof -p cas --lib --test {}",
        required_targets.join(" --test ")
    )
}

/// Mount discovery is local to one changed-source batch: each directory is
/// listed once and each candidate parent is read/parsed once with one parser.
pub(super) struct SiblingTestParents {
    pub(super) parser: Option<cas_code::parser::RustParser>,
    pub(super) directories: std::collections::BTreeMap<std::path::PathBuf, Vec<std::path::PathBuf>>,
    pub(super) mounts: std::collections::BTreeMap<std::path::PathBuf, Vec<std::path::PathBuf>>,
}

impl SiblingTestParents {
    pub(super) fn new() -> Self {
        Self {
            parser: cas_code::parser::RustParser::new().ok(),
            directories: Default::default(),
            mounts: Default::default(),
        }
    }

    /// Resolve a sibling only through an explicit AST mount whose canonical
    /// target is the changed file. Comments and lookalike names prove nothing.
    pub(super) fn parents(&mut self, proof_repo: &std::path::Path, path: &str) -> Option<Vec<String>> {
        let file = std::path::Path::new(path);
        let parent_name = file.file_stem()?.to_str()?.strip_suffix("_tests")?;
        if parent_name.is_empty() {
            return None;
        }
        let directory = file.parent()?;
        let changed_file = proof_repo.join(file).canonicalize().ok()?;
        let parser = self.parser.as_mut()?;
        let candidates = self
            .directories
            .entry(directory.to_path_buf())
            .or_insert_with(|| {
                let mut candidates: Vec<_> = std::fs::read_dir(proof_repo.join(directory))
                    .into_iter()
                    .flatten()
                    .filter_map(Result::ok)
                    .map(|entry| directory.join(entry.file_name()))
                    .filter(|path| path.extension().is_some_and(|extension| extension == "rs"))
                    .collect();
                candidates.sort();
                candidates
            });
        // A parent beside the test directory can mount directory/*_tests.rs.
        let adjacent_parent = directory.parent()?
            .join(format!("{}.rs", directory.file_name()?.to_str()?));
        let mut parents = std::collections::BTreeSet::new();
        // Keep conventional foo/mod.rs mounts, including ../foo_tests.rs.
        for parent in candidates
            .iter()
            .cloned()
            .chain(std::iter::once(directory.join(parent_name).join("mod.rs")))
            .chain(std::iter::once(adjacent_parent))
        {
            if parent == file {
                continue;
            }
            let mounts = self.mounts.entry(parent.clone()).or_insert_with(|| {
                let absolute = proof_repo.join(&parent);
                let Some(directory) = absolute.parent() else {
                    return Vec::new();
                };
                std::fs::read_to_string(&absolute)
                    .ok()
                    .and_then(|body| parser.explicit_external_modules(&body).ok())
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|(_name, relative)| directory.join(relative).canonicalize().ok())
                    .collect()
            });
            if !mounts.contains(&changed_file) {
                continue;
            }
            parents.insert(parent.to_str()?.replace('\\', "/"));
        }
        Some(parents.into_iter().collect())
    }
}

/// Convert changed Rust source paths into crate-relative module paths that
/// proof targets are matched against. Non-source files do not require a
/// library proof target; `mod.rs` names its directory's module. Mounted test
/// siblings keep their physical names for receipts and diagnostics, with an
/// additional Rust module path used only for declaration matching.
pub(crate) fn changed_source_modules(
    proof_repo: &std::path::Path,
    paths: &[String],
) -> Vec<SourceModule> {
    let mut modules = std::collections::BTreeSet::new();
    let mut sibling_tests = None;
    for path in paths {
        let normalized = path.replace('\\', "/");
        let Some((crate_path, source)) = normalized.split_once("/src/") else {
            continue;
        };
        let Some(source) = source.strip_suffix(".rs") else {
            continue;
        };
        let source = source.strip_suffix("/mod").unwrap_or(source);
        let parents = if normalized.ends_with("_tests.rs") {
            sibling_tests
                .get_or_insert_with(SiblingTestParents::new)
                .parents(proof_repo, &normalized)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let test_parent = if let [parent] = parents.as_slice() {
            parent.split_once("/src/")
                .and_then(|(_, source)| source.strip_suffix(".rs"))
                .map(|source| {
                    source.strip_suffix("/mod").unwrap_or(source)
                        .split('/').map(str::to_string).collect()
                })
        } else {
            None
        };
        modules.insert(SourceModule {
            crate_dir: crate_path
                .rsplit('/')
                .next()
                .unwrap_or(crate_path)
                .to_ascii_lowercase(),
            segments: source.split('/').map(str::to_string).collect(),
            test_parent,
            ambiguous_test_parents: if parents.len() > 1 {
                parents
            } else {
                Vec::new()
            },
        });
    }
    modules.into_iter().collect()
}

/// cas-d6eb: the tested packages covering every proof target a widening adds,
/// when each is crate-qualified and tested at `head` in `repo`.
pub(crate) fn receipts_cover_targets(
    cas_root: &std::path::Path,
    repo: &std::path::Path,
    head: &str,
    added: &[String],
) -> Option<Vec<String>> {
    receipt_scope::receipts_cover_targets(cas_root, repo, head, added)
}

/// Return the source modules (crate-relative `a::b` paths) absent from the
/// declared close proof scope.
pub(crate) fn uncovered_blast_radius_modules(
    proof_repo: &std::path::Path,
    changed_paths: &[String],
    proof_targets: &[String],
) -> Vec<String> {
    uncovered_blast_radius_scope(proof_repo, changed_paths, proof_targets).0
}

/// Keep proof-target module names separate from explanatory mount diagnostics.
pub(super) fn uncovered_blast_radius_scope(
    proof_repo: &std::path::Path,
    changed_paths: &[String],
    proof_targets: &[String],
) -> (Vec<String>, String) {
    let proof_targets = cas_types::normalize_proof_targets(proof_targets);
    let mut uncovered = Vec::new();
    let mut ambiguities = Vec::new();
    for module in changed_source_modules(proof_repo, changed_paths) {
        let covered = proof_targets
            .iter()
            .any(|target| proof_target_matches_module(target, &module));
        let name = module.display();
        if !covered && !uncovered.contains(&name) {
            if !module.ambiguous_test_parents.is_empty() {
                ambiguities.push(format!(
                    "{name} (mounting parents: {})",
                    module.ambiguous_test_parents.join(", "),
                ));
            }
            uncovered.push(name);
        }
    }
    let notice = if ambiguities.is_empty() {
        String::new()
    } else {
        format!(
            "; ambiguous test mounts: {}. Declare the physical test module explicitly",
            ambiguities.join("; "),
        )
    };
    (uncovered, notice)
}
