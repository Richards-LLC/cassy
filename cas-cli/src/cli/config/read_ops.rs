use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::cli::Cli;
use crate::cli::config::{
    ConfigDescribeArgs, ConfigDiffArgs, ConfigGetArgs, ConfigListArgs, ConfigResetArgs,
    ConfigSearchArgs, ConfigSetArgs,
};
use crate::config::{Config, registry};
use crate::ui::components::Formatter;
use crate::ui::theme::ActiveTheme;

use crate::cli::config::operator_ops::guard_operator_config;
use crate::cli::config::util::{format_constraint, truncate_description};
use crate::config::operator_policy::InvocationContext;

pub(super) fn host_scoped_key(key: &str) -> bool {
    key.starts_with("hub.")
}

fn config_root_for_key(key: &str, cas_root: &Path) -> PathBuf {
    if host_scoped_key(key) {
        crate::config::host_config_dir()
    } else {
        cas_root.to_path_buf()
    }
}

/// Load project settings with host-scoped values overlaid for the editors.
/// The editor's in-memory view must match the file that reset and save use.
pub(crate) fn load_editor_config(cas_root: &Path) -> anyhow::Result<Config> {
    let mut config = Config::load(cas_root)?;
    let host_config = Config::load(&crate::config::host_config_dir())?;
    for key in host_scoped_config_keys() {
        if let Some(value) = host_config.get(key) {
            config.set(key, &value)?;
        }
    }
    Ok(config)
}

pub(crate) fn editor_config_values(config: &Config) -> HashMap<String, String> {
    let mut values = config.list().into_iter().collect::<HashMap<_, _>>();
    for key in host_scoped_config_keys() {
        if let Some(value) = config.get(key) {
            values.insert(key.to_owned(), value);
        }
    }
    values
}

fn host_scoped_config_keys() -> Vec<&'static str> {
    let mut keys = registry()
        .all_keys()
        .into_iter()
        .filter(|key| host_scoped_key(key))
        .collect::<Vec<_>>();
    keys.sort_unstable();
    keys
}

// Plain `get` stays a machine-readable scalar for `gh --repo "$(cas config get
// issues.repo)"`. Structured and human multi-field views expose provenance.
fn origin_note(config: &Config, key: &str, value: &str) -> &'static str {
    if key == "issues.repo" && !value.is_empty() && config.issue_repo_registry().project.is_none() {
        " (from origin; unset in config)"
    } else if key == "factory.max_workers" && config.max_workers_source() == "user" {
        " (inherited from ~/.cas/config.toml)"
    } else {
        ""
    }
}

fn blank_component_note(config: &Config, key: &str) -> Option<&'static str> {
    if key != "issues.components.cassy" { return None; }
    let raw = config.issues.as_ref()?.components.as_ref()?.cassy.as_deref()?;
    if !raw.trim().is_empty() { return None; }
    Some(if config.cassy_issue_legacy_repo().is_some() {
        "(blank: legacy issues.repo fallback)"
    } else {
        "(blank: issues.repo unset; using component default)"
    })
}

fn with_issue_repo_source(
    mut json: serde_json::Value,
    config: &Config,
    key: &str,
    value: &str,
) -> serde_json::Value {
    if key == "issues.repo" {
        json["source"] = serde_json::json!(if !origin_note(config, key, value).is_empty() {
            "origin"
        } else if config.issue_repo_registry().project.is_some() {
            "config"
        } else {
            "unset"
        });
        json["configured"] = serde_json::json!(config.issue_repo_registry().project.is_some());
    }
    if key == "factory.max_workers" {
        json["source"] = serde_json::json!(config.max_workers_source());
    }
    if blank_component_note(config, key).is_some() {
        let legacy = config.cassy_issue_legacy_repo();
        json["raw_blank"] = serde_json::json!(true);
        json["report_repo"] = serde_json::json!(legacy.map(str::to_owned)
            .unwrap_or_else(|| config.issue_repo_registry().cassy));
        json["report_source"] = serde_json::json!(if legacy.is_some() {
            "issues.repo"
        } else {
            "issues.components.cassy"
        });
    }
    json
}

fn get_output(
    config: &Config, key: &str, value: &str, json: bool,
) -> anyhow::Result<(String, Option<&'static str>)> {
    if json {
        let meta = registry().get(key);
        let json = serde_json::json!({
            "key": key, "value": value,
            "type": meta.map(|m| m.value_type.name()),
            "default": meta.map(|m| m.default),
            "modified": meta.map(|m| m.is_modified(value)).unwrap_or(false)
        });
        Ok((serde_json::to_string_pretty(&with_issue_repo_source(json, config, key, value))?, None))
    } else {
        let inherited = (key == "factory.max_workers" && config.max_workers_source() == "user")
            .then_some("(inherited from ~/.cas/config.toml)");
        Ok((value.to_owned(), blank_component_note(config, key).or(inherited)))
    }
}

pub(crate) fn execute_get(args: &ConfigGetArgs, cli: &Cli, cas_root: &Path) -> anyhow::Result<()> {
    let config_root = config_root_for_key(&args.key, cas_root);
    let config = Config::load(&config_root)?;
    execute_get_internal(&config, &args.key, cli, &config_root)
}

fn execute_get_internal(
    config: &Config,
    key: &str,
    cli: &Cli,
    cas_root: &Path,
) -> anyhow::Result<()> {
    if let Some(value) = config.get_resolved(key, cas_root) {
        let (output, note) = get_output(config, key, &value, cli.json)?;
        println!("{output}");
        if let Some(note) = note {
            eprintln!("{note}");
        }
        Ok(())
    } else {
        if cli.json {
            println!(r#"{{"error":"unknown key","key":"{key}"}}"#);
        } else {
            eprintln!("Unknown config key: {key}");

            // Suggest similar keys
            let suggestions = registry().search(key);
            if !suggestions.is_empty() {
                eprintln!("\nDid you mean:");
                for meta in suggestions.iter().take(3) {
                    eprintln!("  {}", meta.key);
                }
            }
        }
        std::process::exit(1);
    }
}

pub(crate) fn execute_set(args: &ConfigSetArgs, cli: &Cli, cas_root: &Path) -> anyhow::Result<()> {
    let config_root = config_root_for_key(&args.key, cas_root);
    let mut config = Config::load(&config_root)?;
    execute_set_internal(&mut config, &args.key, &args.value, &config_root, cli)
}

/// Set and save one key; a security-relevant key needs the operator
/// (cas-0d4f0). Returns the previous value.
pub(crate) fn set_config_value(
    config: &mut Config,
    key: &str,
    value: &str,
    cas_root: &Path,
    context: impl FnOnce() -> InvocationContext,
) -> anyhow::Result<String> {
    update_config_in_place(
        config,
        key,
        cas_root,
        |before, after| {
            let old_value = before.get(key).unwrap_or_default();
            after.set(key, value)?;
            Ok(old_value)
        },
        |before, after| guard_operator_config(before, after, context),
    )
}

/// A config parsed from the project file alone lacks the `~/.cas/config.toml`
/// layer that `Config::load` applied to `user`.
fn inherit_user_layer(config: &mut Config, user: &Config) {
    config.user_max_workers = user.user_max_workers;
    config.user_supervisor_context_budget_percent = user.user_supervisor_context_budget_percent;
    config.user_llm = user.user_llm.clone();
    config.user_gateway = user.user_gateway.clone();
}

fn explicit_empty_item(key: &str) -> Option<toml_edit::Item> {
    (key == "qa.asset_root").then(|| toml_edit::value(""))
}

/// Apply a validated mutation through the config editor without serializing
/// unrelated defaults back into the document. The guard lets the operator-only
/// write-roots path retain its separate cgroup policy.
pub(crate) fn update_config_in_place<T>(
    config: &mut Config,
    key: &str,
    cas_root: &Path,
    update: impl FnOnce(&Config, &mut Config) -> anyhow::Result<T>,
    guard: impl FnOnce(&Config, &Config) -> anyhow::Result<()>,
) -> anyhow::Result<T> {
    let config_root = config_root_for_key(key, cas_root);
    let _lock = crate::config::lock_project_config(&config_root)?;
    let ConfigKeyDocument {
        path,
        raw,
        mut document,
        serialized_path,
        stored_path,
        alternate_path,
    } = load_config_key_document(key, cas_root)?;
    let mut before: Config = if raw.is_empty() {
        config.clone()
    } else {
        let mut parsed: Config = toml::from_str(&raw)?;
        parsed.set_local_gateway_enabled_from_toml(&raw);
        parsed
    };
    inherit_user_layer(&mut before, config);
    let mut after = before.clone();
    let result = update(&before, &mut after)?;

    let serialized_after = toml::to_string(&after)?;
    let after_document = toml_edit::Document::parse(serialized_after)?;
    let replacement = config_document_item(after_document.as_item(), serialized_path)
        .cloned()
        .or_else(|| {
            (key == "factory.gateway.enabled" && after.local_gateway_enabled() == Some(false))
                .then(|| toml_edit::value(false))
        })
        .or_else(|| explicit_empty_item(key));
    set_config_document_item(&mut document, stored_path, replacement)?;
    if let Some(alternate_path) = alternate_path {
        set_config_document_item(&mut document, alternate_path, None)?;
    }
    if let Some(marker) = upkeep_observe_marker_for_set(key) {
        set_config_document_item(&mut document, marker, None)?;
    }
    let contents = document.to_string();
    let mut saved: Config = toml::from_str(&contents)?;
    saved.set_local_gateway_enabled_from_toml(&contents);
    inherit_user_layer(&mut saved, config);
    guard(&before, &saved)?;
    if contents != raw {
        crate::config::atomic_replace_project_config(&path, &contents)?;
    }
    *config = saved;
    Ok(result)
}

/// Persist changed editor fields individually, then remove requested
/// overrides. This keeps comments and unknown keys and sends host-scoped
/// fields to the same file used by config get/set/reset.
pub(crate) fn save_editor_changes(
    original: &Config,
    edited: &Config,
    pending_resets: &HashSet<String>,
    cas_root: &Path,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        !pending_resets.contains("factory.write_roots"),
        "factory.write_roots is operator-only; use `cas config set factory.write_roots \"\"` to clear it"
    );
    let original_values = original.list().into_iter().collect::<HashMap<_, _>>();
    let mut changes_by_root = BTreeMap::<PathBuf, Vec<(String, Option<String>)>>::new();
    for (key, value) in edited.list() {
        if pending_resets.contains(&key) || original_values.get(&key) == Some(&value) {
            continue;
        }

        let config_root = config_root_for_key(&key, cas_root);
        changes_by_root
            .entry(config_root)
            .or_default()
            .push((key, Some(value)));
    }

    for key in pending_resets {
        let config_root = config_root_for_key(key, cas_root);
        changes_by_root
            .entry(config_root)
            .or_default()
            .push((key.clone(), None));
    }

    let mut saved_config = edited.clone();
    for (key, value) in changes_by_root.values().flatten() {
        if let Some(value) = value {
            saved_config.set(key, value)?;
        }
    }
    let edited_document = toml_edit::Document::parse(toml::to_string(&saved_config)?)?.into_mut();
    // BTreeMap key order gives every multi-file edit the same lock order.
    let _locks = changes_by_root
        .keys()
        .map(|root| crate::config::lock_project_config(root))
        .collect::<std::io::Result<Vec<_>>>()?;
    let mut written_paths = Vec::new();
    for (config_root, mut changes) in changes_by_root {
        changes.sort_by(|left, right| left.0.cmp(&right.0));
        let result = (|| -> anyhow::Result<()> {
            let fallback = Config::load(&config_root)?;
            persist_editor_changes_for_root(
                &config_root,
                &fallback,
                &edited_document,
                &changes,
                &mut written_paths,
            )
        })();
        if let Err(error) = result {
            if written_paths.is_empty() {
                return Err(error);
            }
            let paths = written_paths
                .iter()
                .map(|path: &PathBuf| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(error.context(format!("config save failed; already saved: {paths}")));
        }
    }
    Ok(())
}

/// Apply all editor writes and resets for one config file while the caller
/// holds its stable write lock, preserving comments and unknown keys.
fn persist_editor_changes_for_root(
    config_root: &Path,
    fallback: &Config,
    edited_document: &toml_edit::DocumentMut,
    changes: &[(String, Option<String>)],
    written_paths: &mut Vec<PathBuf>,
) -> anyhow::Result<()> {
    let path = config_root.join("config.toml");
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error.into()),
    };
    let before: Config = if raw.is_empty() {
        fallback.clone()
    } else {
        toml::from_str(&raw)?
    };
    let mut document = toml_edit::Document::parse(raw.as_str())?.into_mut();

    for (key, value) in changes {
        let (serialized_path, stored_path, alternate_path) = config_document_paths(&document, key);
        if value.is_some() {
            if let Some(replacement) = config_document_item(edited_document.as_item(), serialized_path)
                .cloned()
                .or_else(|| explicit_empty_item(key))
            {
                set_config_document_item(&mut document, stored_path, Some(replacement))?;
                if let Some(alternate_path) = alternate_path {
                    set_config_document_item(&mut document, alternate_path, None)?;
                }
                if let Some(marker) = upkeep_observe_marker_for_set(key) {
                    set_config_document_item(&mut document, marker, None)?;
                }
            } else {
                remove_config_document_key(&mut document, stored_path, alternate_path)?;
            }
        } else {
            remove_config_document_key(&mut document, stored_path, alternate_path)?;
        }
    }

    let contents = document.to_string();
    let after: Config = toml::from_str(&contents)?;
    guard_operator_config(&before, &after, InvocationContext::from_process)?;
    if contents != raw {
        crate::config::atomic_replace_project_config(&path, &contents)?;
        written_paths.push(path.clone());
    }
    Ok(())
}

fn config_document_item<'a>(item: &'a toml_edit::Item, path: &str) -> Option<&'a toml_edit::Item> {
    path.split('.')
        .try_fold(item, |item, part| item.as_table_like()?.get(part))
}

fn config_document_paths<'a>(
    document: &toml_edit::DocumentMut,
    key: &'a str,
) -> (&'a str, &'a str, Option<&'a str>) {
    let (serialized_path, alternate_path) = match key {
        "factory.worker_build_jobs" | "factory.cargo_build_jobs" => {
            ("factory.cargo_build_jobs", Some("factory.worker_build_jobs"))
        }
        "staging.staging_dir" | "staging.large_artifact_dir" => {
            ("staging.staging_dir", Some("staging.large_artifact_dir"))
        }
        "harness.agy.transport" | "harness.antigravity.transport" => {
            ("harness.agy.transport", Some("harness.antigravity.transport"))
        }
        _ => (key, None),
    };
    let stored_path = if config_document_item(document.as_item(), serialized_path).is_some() {
        serialized_path
    } else if let Some(alternate_path) = alternate_path.filter(|path| {
        config_document_item(document.as_item(), path).is_some()
    }) {
        alternate_path
    } else {
        serialized_path
    };
    let remove_path = alternate_path.map(|alternate_path| {
        if stored_path == serialized_path {
            alternate_path
        } else {
            serialized_path
        }
    });
    (serialized_path, stored_path, remove_path)
}

struct ConfigKeyDocument<'a> {
    path: PathBuf,
    raw: String,
    document: toml_edit::DocumentMut,
    serialized_path: &'a str,
    stored_path: &'a str,
    alternate_path: Option<&'a str>,
}

/// Resolve a key's host/project file and canonical/alias paths once for all
/// editor, override-detection and reset operations.
fn load_config_key_document<'a>(
    key: &'a str,
    cas_root: &Path,
) -> anyhow::Result<ConfigKeyDocument<'a>> {
    let path = config_root_for_key(key, cas_root).join("config.toml");
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error.into()),
    };
    let document = toml_edit::Document::parse(raw.as_str())?.into_mut();
    let (serialized_path, stored_path, alternate_path) = config_document_paths(&document, key);
    Ok(ConfigKeyDocument {
        path,
        raw,
        document,
        serialized_path,
        stored_path,
        alternate_path,
    })
}

fn remove_config_document_key(
    document: &mut toml_edit::DocumentMut,
    stored_path: &str,
    alternate_path: Option<&str>,
) -> anyhow::Result<bool> {
    let stored_exists = config_document_item(document.as_item(), stored_path).is_some();
    let alternate_exists = alternate_path
        .is_some_and(|path| config_document_item(document.as_item(), path).is_some());
    set_config_document_item(document, stored_path, None)?;
    if let Some(alternate_path) = alternate_path {
        set_config_document_item(document, alternate_path, None)?;
    }
    Ok(stored_exists || alternate_exists)
}

fn upkeep_observe_marker_for_set(key: &str) -> Option<&'static str> {
    match key {
        "upkeep.codemap" => Some("upkeep.observe_since.codemap"),
        "upkeep.product_overview" => Some("upkeep.observe_since.product_overview"),
        "qa.registry.enforce" => Some("upkeep.observe_since.registry"),
        _ => None,
    }
}

fn set_config_document_item(
    document: &mut toml_edit::DocumentMut,
    path: &str,
    replacement: Option<toml_edit::Item>,
) -> anyhow::Result<()> {
    let parts: Vec<_> = path.split('.').collect();
    anyhow::ensure!(!parts.is_empty(), "config key must not be empty");
    set_config_document_path(document.as_item_mut(), &parts, replacement)
}

fn set_config_document_path(
    item: &mut toml_edit::Item,
    parts: &[&str],
    replacement: Option<toml_edit::Item>,
) -> anyhow::Result<()> {
    let Some((part, rest)) = parts.split_first() else {
        return Ok(());
    };
    let parent_is_inline = item.as_value().is_some_and(toml_edit::Value::is_inline_table);
    let table = item
        .as_table_like_mut()
        .ok_or_else(|| anyhow::anyhow!("config key path parent for {part} is not a table"))?;

    if rest.is_empty() {
        if let Some(replacement) = replacement {
            let mut replacement = replacement;
            if let Some(existing) = table.get_mut(part) {
                let old_decor = existing.as_value().map(|value| value.decor().clone());
                if let (Some(decor), Some(new_value)) = (old_decor, replacement.as_value_mut()) {
                    *new_value.decor_mut() = decor;
                }
                *existing = replacement;
            } else {
                table.insert(part, replacement);
            }
        } else {
            table.remove(part);
        }
        return Ok(());
    }

    if table.get(part).is_none() {
        if replacement.is_none() {
            return Ok(());
        }
        let child = if parent_is_inline {
            toml_edit::Item::Value(toml_edit::Value::InlineTable(
                toml_edit::InlineTable::new(),
            ))
        } else {
            let mut child = toml_edit::Table::new();
            child.set_implicit(true);
            toml_edit::Item::Table(child)
        };
        table.insert(part, child);
    }
    let child = table
        .get_mut(part)
        .expect("just-created or previously present config table");
    set_config_document_path(child, rest, replacement)
}

/// Whether the file contains a stored override for this key or its serde alias.
pub(in crate::cli) fn config_key_has_override(key: &str, cas_root: &Path) -> anyhow::Result<bool> {
    let key_document = load_config_key_document(key, cas_root)?;
    let stored_exists =
        config_document_item(key_document.document.as_item(), key_document.stored_path).is_some();
    let alternate_exists = key_document.alternate_path.is_some_and(|path| {
        config_document_item(key_document.document.as_item(), path).is_some()
    });
    Ok(stored_exists || alternate_exists)
}

/// Remove the stored override without serializing defaults back into the file.
/// Keep the same operator guard and atomic writer as other config mutations.
pub(in crate::cli) fn reset_config_value(
    key: &str,
    cas_root: &Path,
) -> anyhow::Result<(String, String)> {
    anyhow::ensure!(key != "factory.write_roots",
        "factory.write_roots is operator-only; use `cas config set factory.write_roots \"\"` to clear it");
    let config_root = config_root_for_key(key, cas_root);
    let _lock = crate::config::lock_project_config(&config_root)?;
    let ConfigKeyDocument {
        path,
        raw,
        mut document,
        stored_path,
        alternate_path,
        ..
    } = load_config_key_document(key, cas_root)?;
    let user = Config::load(&config_root)?;
    let mut before: Config = toml::from_str(&raw)?;
    before.set_local_gateway_enabled_from_toml(&raw);
    let removed = remove_config_document_key(&mut document, stored_path, alternate_path)?;
    let contents = document.to_string();
    let mut after: Config = toml::from_str(&contents)?;
    after.set_local_gateway_enabled_from_toml(&contents);
    // Report the value the project resolves after reset, including inheritance.
    for config in [&mut before, &mut after] {
        inherit_user_layer(config, &user);
    }
    guard_operator_config(&before, &after, InvocationContext::from_process)?;
    if removed {
        crate::config::atomic_replace_project_config(&path, &contents)?;
    }
    Ok((
        before.get(key).unwrap_or_default(),
        after.get(key).unwrap_or_default(),
    ))
}

#[derive(serde::Serialize)]
struct EnforcementWarning {
    artifact: &'static str,
    drift_count: usize,
    unit: &'static str,
    measured_ref: String,
}

fn enforcement_warning(
    config: &Config,
    key: &str,
    old: &str,
    value: &str,
    cas_root: &Path,
) -> Option<EnforcementWarning> {
    if value != "enforce"
        || !matches!(old, "off" | "observe")
        || upkeep_observe_marker_for_set(key).is_none()
    {
        return None;
    }
    use crate::hooks::handlers::handlers_events::docs_freshness::{Measurement, UpkeepReport};
    let report = UpkeepReport::at(&Measurement::integration_for_store(cas_root), &config.qa());
    let artifact = report.for_key(key)?;
    let count = artifact.drift_count.filter(|count| *count > 0)?;
    Some(EnforcementWarning {
        artifact: artifact.name,
        drift_count: count,
        unit: artifact.unit,
        measured_ref: report.measured_ref,
    })
}

fn execute_set_internal(
    config: &mut Config,
    key: &str,
    value: &str,
    cas_root: &std::path::Path,
    cli: &Cli,
) -> anyhow::Result<()> {
    let old_value = set_config_value(
        config,
        key,
        value,
        cas_root,
        InvocationContext::from_process,
    )?;

    // Measurement is best effort after the successful save, outside its config lock.
    let drift = enforcement_warning(config, key, &old_value, value, cas_root);
    let reviewer_warning = if !config.llm().local_only && key == "llm.reviewer.harness"
        && let Ok(harness) = value.parse()
        && cas_factory::reviewer_recipe_for_cli(harness).is_err()
    {
        Some(format!(
            "{} cannot run automatic review. Choose claude, codex or agy.",
            harness.display_name()
        ))
    } else {
        None
    };
    if cli.json {
        let mut warnings = Vec::new();
        if let Some(warning) = drift {
            warnings.push(serde_json::to_value(warning)?);
        }
        if let Some(message) = reviewer_warning {
            warnings.push(serde_json::json!({ "message": message }));
        }
        let json = serde_json::json!({
            "key": key,
            "old_value": old_value,
            "new_value": value,
            "warnings": warnings
        });
        println!("{}", serde_json::to_string(&json)?);
    } else {
        let theme = ActiveTheme::default();
        let mut out = std::io::stdout();
        let mut fmt = Formatter::stdout(&mut out, theme);
        let shadowed_mode = (key == "hub.tailscale_serve")
            .then(|| config.hub.as_ref().and_then(|hub| hub.transport_mode))
            .flatten();
        if let Some(mode) = shadowed_mode {
            let effective_value = config.get(key).unwrap_or_else(|| value.to_owned());
            let requested_mode = if value == "true" { "auto" } else { "loopback" };
            fmt.warning(&format!(
                "Legacy {key} = {value} saved; ignored by hub.transport_mode."
            ))?;
            fmt.write_raw(&format!(
                "  Effective value: {key} = {effective_value} (transport_mode = {}).",
                mode.as_str()
            ))?;
            fmt.newline()?;
            fmt.write_raw(&format!(
                "  Use: cas config set hub.transport_mode {requested_mode}"
            ))?;
            fmt.newline()?;
        } else {
            fmt.success(&format!("Set {key} = {value}"))?;
            if !old_value.is_empty() && old_value != value {
                fmt.write_raw("  ")?;
                fmt.write_muted(&format!("was: {old_value}"))?;
                fmt.newline()?;
            }
        }
        if let Some(message) = reviewer_warning {
            fmt.warning(&message)?;
        }
        if let Some(warning) = drift {
            fmt.write_raw(&format!(
                "WARNING: {} drift: {} {}",
                warning.artifact, warning.drift_count, warning.unit
            ))?;
            fmt.newline()?;
            let measured = crate::cli::qa::measured_ref_line(&warning.measured_ref);
            fmt.write_raw(&measured)?;
            fmt.newline()?;
            fmt.write_raw("Review: cas qa journeys --status")?;
            fmt.newline()?;
            if measured != format!("Measured ref: {}", warning.measured_ref) {
                fmt.write_raw("Full ref: cas qa journeys --status --json")?;
                fmt.newline()?;
            }
        }
    }
    Ok(())
}

pub(crate) fn execute_list(
    args: &ConfigListArgs,
    cli: &Cli,
    cas_root: &Path,
) -> anyhow::Result<()> {
    let config = Config::load(cas_root)?;
    let reg = registry();

    let mut items: HashMap<String, String> = config.list().into_iter().collect();
    let host_config = Config::load(&crate::config::host_config_dir())?;
    for (key, value) in host_config.list() {
        if host_scoped_key(&key) {
            items.insert(key, value);
        }
    }
    items.insert(
        "issues.repo".into(),
        config
            .get_resolved("issues.repo", cas_root)
            .unwrap_or_default(),
    );

    if cli.json {
        let mut result = serde_json::Map::new();

        for section in reg.sections() {
            if let Some(filter_section) = &args.section {
                if !section.starts_with(filter_section.as_str()) {
                    continue;
                }
            }

            let mut section_items = serde_json::Map::new();
            for meta in reg.configs_in_section(section) {
                if !args.all && meta.advanced {
                    continue;
                }

                let value = items
                    .get(meta.key)
                    .cloned()
                    .unwrap_or_else(|| meta.default.to_string());
                let is_modified = meta.is_modified(&value);

                if args.modified && !is_modified {
                    continue;
                }

                section_items.insert(
                    meta.key.to_string(),
                    with_issue_repo_source(
                        serde_json::json!({
                            "value": value,
                            "default": meta.default,
                            "type": meta.value_type.name(),
                            "modified": is_modified,
                            "description": meta.description
                        }),
                        &config,
                        meta.key,
                        &value,
                    ),
                );
            }

            if !section_items.is_empty() {
                result.insert(
                    section.to_string(),
                    serde_json::Value::Object(section_items),
                );
            }
        }

        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::Value::Object(result))?
        );
    } else {
        let theme = ActiveTheme::default();
        let mut out = std::io::stdout();
        let mut fmt = Formatter::stdout(&mut out, theme);

        if args.section.as_deref().is_none_or(|section| "llm".starts_with(section)) {
            let llm = config.llm();
            fmt.write_raw(&cas_factory::spec_resolver::local_summary(cas_root, llm.local_only, &llm.local))?;
            fmt.newline()?;
        }
        fmt.subheading("Configuration:")?;
        fmt.newline()?;

        for section in reg.sections() {
            if let Some(filter_section) = &args.section {
                if !section.starts_with(filter_section.as_str()) {
                    continue;
                }
            }

            let section_configs: Vec<_> = reg
                .configs_in_section(section)
                .into_iter()
                .filter(|m| args.all || !m.advanced)
                .filter(|m| {
                    if args.modified {
                        let value = items
                            .get(m.key)
                            .cloned()
                            .unwrap_or_else(|| m.default.to_string());
                        m.is_modified(&value)
                    } else {
                        true
                    }
                })
                .collect();

            if section_configs.is_empty() {
                continue;
            }

            // Section header
            let section_desc = reg.section_description(section).unwrap_or(section);
            fmt.write_accent(&format!("## {section}"))?;
            fmt.write_raw(" ")?;
            fmt.write_muted(&format!("({section_desc})"))?;
            fmt.newline()?;

            for meta in section_configs {
                let value = items
                    .get(meta.key)
                    .cloned()
                    .unwrap_or_else(|| meta.default.to_string());
                let is_modified = meta.is_modified(&value);

                let modified_marker = if is_modified { "*" } else { " " };
                let advanced_marker = if meta.advanced { " [adv]" } else { "" };

                fmt.write_raw(&format!("  {modified_marker}"))?;
                if is_modified {
                    let warn_color = fmt.theme().palette.text_warning;
                    fmt.write_colored(meta.key, warn_color)?;
                    fmt.write_raw(" = ")?;
                    let success_color = fmt.theme().palette.text_success;
                    fmt.write_bold_colored(&value, success_color)?;
                } else {
                    fmt.write_raw(meta.key)?;
                    fmt.write_raw(" = ")?;
                    fmt.write_muted(&value)?;
                }
                fmt.write_muted(origin_note(&config, meta.key, &value))?;
                if !advanced_marker.is_empty() {
                    fmt.write_muted(advanced_marker)?;
                }
                fmt.newline()?;
            }
            fmt.newline()?;
        }

        if !args.all {
            let advanced_count = reg.advanced_configs().len();
            fmt.write_muted(&format!(
                "(Use --all to show {advanced_count} advanced options)"
            ))?;
            fmt.newline()?;
        }

        if Config::is_sync_disabled() {
            fmt.newline()?;
            fmt.warning("Sync is disabled via MEM_SYNC_DISABLED environment variable")?;
        }
    }

    Ok(())
}

pub(crate) fn execute_describe(
    args: &ConfigDescribeArgs,
    cli: &Cli,
    cas_root: &Path,
) -> anyhow::Result<()> {
    let config = Config::load(cas_root)?;
    let reg = registry();

    if let Some(meta) = reg.get(&args.key) {
        let current_value = config
            .get_resolved(&args.key, cas_root)
            .unwrap_or_else(|| meta.default.to_string());
        let is_modified = meta.is_modified(&current_value);

        if cli.json {
            let json = serde_json::json!({
                "key": meta.key,
                "name": meta.name,
                "section": meta.section,
                "description": meta.description,
                "type": meta.value_type.name(),
                "default": meta.default,
                "current_value": current_value,
                "modified": is_modified,
                "advanced": meta.advanced,
                "requires_feature": meta.requires_feature,
                "constraint": format_constraint(&meta.constraint),
                "examples": meta.examples()
            });
            println!(
                "{}",
                serde_json::to_string_pretty(&with_issue_repo_source(
                    json,
                    &config,
                    &args.key,
                    &current_value
                ))?
            );
        } else {
            let theme = ActiveTheme::default();
            let mut out = std::io::stdout();
            let mut fmt = Formatter::stdout(&mut out, theme);

            fmt.write_bold(&format!("## {}", meta.name))?;
            fmt.newline()?;
            fmt.newline()?;
            fmt.field("Key", meta.key)?;
            fmt.field("Section", meta.section)?;
            fmt.field("Type", meta.value_type.name())?;
            fmt.newline()?;
            fmt.subheading("Description:")?;
            fmt.write_raw(&format!("  {}", meta.description))?;
            fmt.newline()?;
            fmt.newline()?;

            let current_display = if is_modified {
                format!("{current_value} (modified)")
            } else {
                current_value.clone()
            };
            fmt.field(
                "Current",
                &format!(
                    "{current_display}{}",
                    origin_note(&config, &args.key, &current_value)
                ),
            )?;
            fmt.write_raw("Default:     ")?;
            fmt.write_muted(meta.default)?;
            fmt.newline()?;

            let constraint_str = format_constraint(&meta.constraint);
            if !constraint_str.is_empty() {
                fmt.field("Constraint", &constraint_str)?;
            }

            fmt.newline()?;
            fmt.write_raw("Examples:    ")?;
            fmt.write_muted(&meta.examples().join(", "))?;
            fmt.newline()?;

            if meta.advanced {
                fmt.newline()?;
                fmt.write_muted("Note: This is an advanced option")?;
                fmt.newline()?;
            }

            if let Some(feature) = meta.requires_feature {
                fmt.write_muted(&format!("Note: Requires feature '{feature}'"))?;
                fmt.newline()?;
            }
        }
        Ok(())
    } else {
        if cli.json {
            println!(r#"{{"error":"unknown key","key":"{}"}}"#, args.key);
        } else {
            eprintln!("Unknown config key: {}", args.key);

            // Suggest similar keys
            let suggestions = reg.search(&args.key);
            if !suggestions.is_empty() {
                eprintln!("\nDid you mean:");
                for meta in suggestions.iter().take(5) {
                    eprintln!("  {} - {}", meta.key, meta.name);
                }
            }
        }
        std::process::exit(1);
    }
}

pub(crate) fn execute_diff(
    args: &ConfigDiffArgs,
    cli: &Cli,
    cas_root: &Path,
) -> anyhow::Result<()> {
    let config = Config::load(cas_root)?;
    let reg = registry();

    let items: HashMap<String, String> = config.list().into_iter().collect();

    let mut diffs: Vec<(&str, String, &str)> = Vec::new();

    for key in reg.all_keys() {
        if let Some(meta) = reg.get(key) {
            if !args.all && meta.advanced {
                continue;
            }

            let current = items
                .get(key)
                .cloned()
                .unwrap_or_else(|| meta.default.to_string());
            if meta.is_modified(&current) {
                diffs.push((key, current, meta.default));
            }
        }
    }

    if cli.json {
        let json: Vec<_> = diffs
            .iter()
            .map(|(key, current, default)| {
                serde_json::json!({
                    "key": key,
                    "current": current,
                    "default": default
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&json)?);
    } else {
        let theme = ActiveTheme::default();
        let mut out = std::io::stdout();
        let mut fmt = Formatter::stdout(&mut out, theme);

        if diffs.is_empty() {
            fmt.success("No differences from default configuration")?;
        } else {
            fmt.write_accent("Configuration differences from defaults:")?;
            fmt.newline()?;
            fmt.newline()?;
            for (key, current, default) in &diffs {
                fmt.write_raw("  ")?;
                let warn_color = fmt.theme().palette.text_warning;
                fmt.write_colored(key, warn_color)?;
                fmt.write_raw(" = ")?;
                let success_color = fmt.theme().palette.text_success;
                fmt.write_bold_colored(current, success_color)?;
                fmt.newline()?;
                fmt.write_raw("    ")?;
                fmt.write_muted(&format!("default: {default}"))?;
                fmt.newline()?;
            }
            fmt.newline()?;
            fmt.write_raw(&format!("{} option(s) modified", diffs.len()))?;
            fmt.newline()?;
        }
    }

    Ok(())
}

// gate-audit[force]: selector Confirms a requested configuration reset; immutable operator policy still applies.
pub(crate) fn execute_reset(
    args: &ConfigResetArgs,
    cli: &Cli,
    cas_root: &Path,
) -> anyhow::Result<()> {
    let config_root = config_root_for_key(&args.key, cas_root);
    let mut config = Config::load(&config_root)?;
    let reg = registry();

    if args.key == "all" {
        if !args.force {
            eprintln!("This will reset ALL config options to defaults.");
            eprintln!("Use --force to confirm.");
            std::process::exit(1);
        }

        // Reset to default config
        let reset = Config::default();
        guard_operator_config(&config, &reset, InvocationContext::from_process)?;
        config = reset;
        config.save(&config_root)?;

        if cli.json {
            println!(r#"{{"reset":"all","count":{}}}"#, reg.count());
        } else {
            println!("Reset all {} options to defaults", reg.count());
        }
    } else if reg.get(&args.key).is_some() {
        let (old_value, new_value) = reset_config_value(&args.key, &config_root)?;

        let inherited = args.key == "factory.max_workers" && config.user_max_workers.is_some();
        if cli.json {
            let mut json = serde_json::json!({
                "key": args.key,
                "old_value": old_value,
                "new_value": new_value
            });
            if args.key == "factory.max_workers" {
                json["source"] = serde_json::json!(if inherited { "user" } else { "default" });
            }
            println!("{}", serde_json::to_string(&json)?);
        } else if inherited {
            println!("Reset {} to inherited ~/.cas/config.toml value: {}", args.key, new_value);
            if old_value != new_value {
                println!("  (was: {old_value})");
            }
        } else {
            println!("Reset {} to default: {}", args.key, new_value);
            if old_value != new_value {
                println!("  (was: {old_value})");
            }
        }
    } else {
        if cli.json {
            println!(r#"{{"error":"unknown key","key":"{}"}}"#, args.key);
        } else {
            eprintln!("Unknown config key: {}", args.key);
        }
        std::process::exit(1);
    }

    Ok(())
}

pub(crate) fn execute_search(
    args: &ConfigSearchArgs,
    cli: &Cli,
    cas_root: &Path,
) -> anyhow::Result<()> {
    let config = Config::load(cas_root)?;
    let reg = registry();

    let results = reg.search(&args.query);

    if cli.json {
        let json: Vec<_> = results
            .iter()
            .map(|meta| {
                let current = config
                    .get_resolved(meta.key, cas_root)
                    .unwrap_or_else(|| meta.default.to_string());
                with_issue_repo_source(
                    serde_json::json!({
                        "key": meta.key,
                        "name": meta.name,
                        "description": meta.description,
                        "current_value": current,
                        "default": meta.default,
                        "type": meta.value_type.name()
                    }),
                    &config,
                    meta.key,
                    &current,
                )
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&json)?);
    } else if results.is_empty() {
        println!("No config options matching '{}'", args.query);
    } else {
        println!("Config options matching '{}':", args.query);
        println!();
        for meta in results {
            let current = config
                .get_resolved(meta.key, cas_root)
                .unwrap_or_else(|| meta.default.to_string());
            let modified = if meta.is_modified(&current) { "*" } else { " " };
            println!("{}{}", modified, meta.key);
            println!(
                "    {} = {}{}",
                meta.name,
                current,
                origin_note(&config, meta.key, &current)
            );
            println!("    {}", truncate_description(meta.description, 60));
            println!();
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_project_config_set_redirects_without_mutation_cas_7e73() {
        use clap::Parser;
        let env = crate::test_env_guard::TestEnvGuard::temp_home();
        let root = env.home().join(".cas");
        std::fs::create_dir_all(&root).unwrap();
        let original = "[project]\ncanonical_id = \"cas-src\"\n";
        std::fs::write(root.join("config.toml"), original).unwrap();
        let cli = Cli::parse_from(["cas", "config", "set", "project.canonical_id", "other-project"]);
        let error = execute_set(&ConfigSetArgs {
            key: "project.canonical_id".into(), value: "other-project".into(), store: Default::default(),
        }, &cli, &root).unwrap_err();
        assert!(error.to_string().contains("PROJECT_CANONICAL_ID_REDIRECT"), "{error:#}");
        assert_eq!(std::fs::read_to_string(root.join("config.toml")).unwrap(), original);
    }

    #[test]
    fn draft_rule_ttl_round_trips_and_resets() {
        let env = crate::test_env_guard::TestEnvGuard::temp_home();
        let root = env.home().join(".cas");
        std::fs::create_dir_all(&root).unwrap();
        let key = "rules.draft_ttl_days";
        let mut config = Config::default();
        assert_eq!(config.get(key).as_deref(), Some("30"));
        config.set(key, "7").unwrap();
        config.save(&root).unwrap();
        let loaded = Config::load(&root).unwrap();
        assert_eq!(loaded.get(key).as_deref(), Some("7"));
        assert!(loaded.list().contains(&(key.into(), "7".into())));
        assert_eq!(reset_config_value(key, &root).unwrap(), ("7".into(), "30".into()));
        assert_eq!(Config::load(&root).unwrap().get(key).as_deref(), Some("30"));
    }

    #[test]
    fn project_without_override_reads_and_resets_to_user_max_workers_cas_65b9() {
        let env = crate::test_env_guard::TestEnvGuard::temp_home();
        let user = env.home().join(".cas");
        let project = env.home().join("project/.cas");
        std::fs::create_dir_all(&user).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        let key = "factory.max_workers";
        let resolved = |root: &Path| {
            let config = Config::load(root).unwrap();
            let listed = config.list().into_iter().find(|(k, _)| k == key).unwrap().1;
            assert_eq!(config.get(key).unwrap(), listed);
            (listed, config.max_workers_source())
        };

        assert_eq!(resolved(&project), ("8".into(), "default"));
        std::fs::write(user.join("config.toml"), "[factory]\nmax_workers = 20\n").unwrap();
        assert_eq!(resolved(&project), ("20".into(), "user"));
        std::fs::write(project.join("config.toml"), "[factory]\nmax_workers = 12\n").unwrap();
        assert_eq!(resolved(&project), ("12".into(), "project"));

        assert_eq!(reset_config_value(key, &project).unwrap(), ("12".into(), "20".into()));
        assert_eq!(resolved(&project), ("20".into(), "user"));
        // Saving an unrelated factory key must not pin the inherited value.
        let mut config = Config::load(&project).unwrap();
        set_config_value(&mut config, "factory.nice_cargo", "false", &project, InvocationContext::from_process).unwrap();
        config.save(&project).unwrap();
        assert_eq!(resolved(&project), ("20".into(), "user"));
    }

    #[test]
    fn supervisor_budget_set_reports_inherited_percent_and_editor_keeps_explicit_ceiling() {
        let env = crate::test_env_guard::TestEnvGuard::temp_home();
        let user = env.home().join(".cas");
        let project = env.home().join("project/.cas");
        std::fs::create_dir_all(&user).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(user.join("config.toml"), "[factory]\nsupervisor_context_budget_percent = 70\n").unwrap();
        std::fs::write(project.join("config.toml"), "[factory]\ncommander_mirror_enabled = false\n").unwrap();
        let mut config = Config::load(&project).unwrap();
        let key = "factory.supervisor_context_budget_percent";
        assert_eq!(set_config_value(&mut config, key, "90", &project, InvocationContext::from_process).unwrap(), "70");

        let cap = "factory.supervisor_wake_input_budget";
        let original = load_editor_config(&project).unwrap();
        assert_eq!(original.get(cap).as_deref(), Some("(default)"));
        let mut edited = original.clone();
        edited.set(cap, "300000").unwrap();
        save_editor_changes(&original, &edited, &HashSet::new(), &project).unwrap();
        assert_eq!(Config::load(&project).unwrap().factory().supervisor_wake_input_budget, Some(300_000));
    }

    #[test]
    fn editor_saves_and_clears_every_role_model_key_cas_010f0() {
        let env = crate::test_env_guard::TestEnvGuard::temp_home();
        let root = env.home().join("project/.cas");
        std::fs::create_dir_all(&root).unwrap();
        let keys: Vec<String> = ["supervisor", "worker", "reviewer"].iter()
            .flat_map(|role| ["harness", "model", "reasoning_effort"].map(|field| format!("llm.{role}.{field}")))
            .collect();
        for values in [["codex", "o4-mini", "high"], ["(inherit)"; 3]] {
            let original = Config::load(&root).unwrap();
            let mut edited = original.clone();
            for (key, value) in keys.iter().zip(values.iter().cycle()) {
                edited.set(key, value).unwrap();
            }
            // The editor's reset sets the default and marks the key.
            let resets = keys.iter().filter(|_| values[0] == "(inherit)").cloned().collect();
            save_editor_changes(&original, &edited, &resets, &root).unwrap();
            let saved = Config::load(&root).unwrap();
            for (key, value) in keys.iter().zip(values.iter().cycle()) {
                assert_eq!(saved.get(key).as_deref(), Some(*value), "{key}");
            }
            let on_disk = std::fs::read_to_string(root.join("config.toml")).unwrap();
            assert!(!on_disk.contains("(inherit)"), "{on_disk}");
        }
    }

    #[test]
    fn empty_project_asset_root_overrides_user_root_cas_9a64() {
        let env = crate::test_env_guard::TestEnvGuard::temp_home();
        let dir = |name: &str, config: &str| {
            let root = env.home().join(name).join(".cas");
            std::fs::create_dir_all(&root).unwrap();
            if !config.is_empty() {
                std::fs::write(root.join("config.toml"), config).unwrap();
            }
            root
        };
        dir("", "[qa]\nasset_root = 'user/dist'\n");
        let project = "[qa]\nasset_root = 'apps/site/dist'\n";
        let cli_root = dir("cli", project);
        let editor_root = dir("editor", project);
        let saved_root = dir("saved", project);
        let untouched = dir("untouched", "");
        let resolved = |root: &Path| Config::load(root).unwrap().qa().asset_root;

        let mut config = Config::load(&cli_root).unwrap();
        set_config_value(&mut config, "qa.asset_root", "", &cli_root, InvocationContext::from_process).unwrap();
        assert_eq!(resolved(&cli_root), "");

        let original = Config::load(&editor_root).unwrap();
        let mut edited = original.clone();
        edited.set("qa.asset_root", "").unwrap();
        save_editor_changes(&original, &edited, &HashSet::new(), &editor_root).unwrap();
        assert_eq!(resolved(&editor_root), "");

        let mut config = Config::load(&saved_root).unwrap();
        config.set("qa.asset_root", "").unwrap();
        config.save(&saved_root).unwrap();
        assert_eq!(resolved(&saved_root), "");

        let mut config = Config::load(&untouched).unwrap();
        set_config_value(&mut config, "qa.max_rounds", "5", &untouched, InvocationContext::from_process).unwrap();
        let mut config = Config::load(&untouched).unwrap();
        config.set("qa.max_rounds", "6").unwrap();
        config.save(&untouched).unwrap();
        let saved = std::fs::read_to_string(untouched.join("config.toml")).unwrap();
        assert!(!saved.contains("asset_root"), "{saved}");
        assert_eq!(resolved(&untouched), "user/dist");
    }

    #[test]
    fn config_reset_maps_registry_keys_to_serialized_toml_paths() {
        let registry = crate::config::registry();
        let mut keys = registry.all_keys();
        keys.extend(["factory.cargo_build_jobs", "staging.large_artifact_dir"]);
        keys.sort_unstable();
        keys.dedup();

        for key in keys {
            let mut document = if key == "factory.write_roots" {
                let mut config = Config::default();
                config.set_factory_write_roots(vec!["/tmp/cas-config-path".into()]);
                toml_edit::Document::parse(toml::to_string(&config).unwrap())
                    .unwrap()
                    .into_mut()
            } else {
                let meta = registry
                    .get(key)
                    .or_else(|| match key {
                        "factory.cargo_build_jobs" => registry.get("factory.worker_build_jobs"),
                        "staging.large_artifact_dir" => registry.get("staging.staging_dir"),
                        _ => None,
                    })
                    .expect("registered key or compatibility alias");
                let mut candidates = vec![meta.default.to_owned()];
                if key == "factory.scratch_root" {
                    candidates.push("/tmp/cas-config-path".into());
                } else if key == "factory.gateway.endpoint" || key == "factory.gateway.dashboard" {
                    candidates.push("http://127.0.0.1:8317".into());
                } else if key == "qa.deployed_origins" {
                    candidates.push("https://example.com".into());
                } else if key == "slack.channels" {
                    candidates.push(r#"["C123"]"#.into());
                } else if key == "slack.stakeholder_contacts" {
                    candidates.push(
                        r#"[{"workspace_id":"T123","user_id":"U123","minimum_interval_secs":60,"mode":"warn"}]"#.into(),
                    );
                } else if key.starts_with("issues.") {
                    candidates.push("example/repo".into());
                }
                if let crate::config::Constraint::OneOf(values) = &meta.constraint {
                    candidates.extend(values.iter().cloned());
                }
                candidates.extend(meta.examples().into_iter().map(str::to_owned));
                candidates.extend(
                    ["example", "example/repo", "/tmp/cas-config-path", "https://example.com"]
                        .into_iter()
                        .map(str::to_owned),
                );
                candidates.sort();
                candidates.dedup();

                let mut resolved = None;
                for value in candidates {
                    let mut config = Config::default();
                    if config.set(key, &value).is_err() {
                        continue;
                    }
                    let raw = toml::to_string(&config).unwrap();
                    let candidate = toml_edit::Document::parse(raw).unwrap().into_mut();
                    let (_, stored_path, _) = config_document_paths(&candidate, key);
                    if config_document_item(candidate.as_item(), stored_path).is_some() {
                        resolved = Some(candidate);
                        break;
                    }
                }
                resolved.unwrap_or_else(|| panic!("no TOML value materialized registry key {key}"))
            };

            let (_, stored_path, alternate_path) = config_document_paths(&document, key);
            assert!(
                config_document_item(document.as_item(), stored_path).is_some(),
                "registry key {key} did not resolve to TOML path {stored_path}"
            );
            assert!(
                remove_config_document_key(&mut document, stored_path, alternate_path).unwrap(),
                "{key}"
            );
            assert!(
                config_document_item(document.as_item(), stored_path).is_none(),
                "reset did not remove the serialized TOML path {stored_path} for {key}"
            );
            if let Some(alternate_path) = alternate_path {
                assert!(config_document_item(document.as_item(), alternate_path).is_none(), "{key}");
            }
        }
    }

    #[test]
    fn config_reset_removes_canonical_toml_path_for_registry_alias() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(dir.path()).unwrap();
        std::fs::write(
            root.join("config.toml"),
            "[factory]\ncargo_build_jobs = \"4\"\n",
        )
        .unwrap();

        reset_config_value("factory.worker_build_jobs", &root).unwrap();

        let saved = std::fs::read_to_string(root.join("config.toml")).unwrap();
        let document: toml::Value = toml::from_str(&saved).unwrap();
        assert!(document["factory"].get("cargo_build_jobs").is_none(), "{saved}");

        // Each name sets, reads and resets what the other one wrote.
        let transport = |root: &Path| Config::load(root).unwrap().get("harness.agy.transport").unwrap();
        for (set, reset) in [("harness.antigravity.transport", "harness.agy.transport"), ("harness.agy.transport", "harness.antigravity.transport")] {
            let mut config = Config::load(&root).unwrap();
            set_config_value(&mut config, set, "acp", &root, InvocationContext::from_process).unwrap();
            assert_eq!(transport(&root), "acp", "{set}");
            reset_config_value(reset, &root).unwrap();
            assert_eq!(transport(&root), "pty", "{reset}");
        }
    }

    #[test]
    fn cas_337b_config_reset_removes_key_and_restores_fallback() {
        use clap::Parser;
        let env = crate::test_env_guard::TestEnvGuard::temp_home();
        let root = env.home().join(".cas");
        std::fs::create_dir_all(&root).unwrap();
        let original = "# keep host policy\n[hub]\ntailscale_serve = false\n";
        std::fs::write(root.join("config.toml"), format!("{original}transport_mode = \"required\"\n")).unwrap();
        let cli = Cli::parse_from(["cas", "config", "reset", "hub.transport_mode"]);
        execute_reset(&ConfigResetArgs {
            key: "hub.transport_mode".into(),
            force: false,
            store: Default::default(),
        }, &cli, &root).unwrap();
        let saved = std::fs::read_to_string(root.join("config.toml")).unwrap();
        let document: toml::Value = toml::from_str(&saved).unwrap();
        assert!(document["hub"].get("transport_mode").is_none(), "reset persisted an override: {saved}");
        assert_eq!(Config::load(&root).unwrap().hub.unwrap().transport_mode(), crate::config::HubTransportMode::Loopback);
        assert_eq!(saved, original, "reset must preserve unrelated settings and comments");
    }

    #[test]
    fn config_reset_gateway_enabled_reports_local_false_before_global_true_cas_1d28() {
        let env = crate::test_env_guard::TestEnvGuard::temp_home();
        let host = env.home().join(".cas");
        std::fs::create_dir_all(&host).unwrap();
        std::fs::write(host.join("config.toml"), "[factory.gateway]\nenabled = true\n").unwrap();
        let project = env.home().join("repo/.cas");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("config.toml"), "[factory.gateway]\nenabled = false\n").unwrap();

        let (old_value, new_value) = reset_config_value("factory.gateway.enabled", &project).unwrap();
        assert_eq!(old_value, "false");
        assert_eq!(new_value, "true");
        assert!(Config::load(&project).unwrap().factory().gateway.enabled);
    }

    #[test]
    fn config_get_explains_raw_blank_cassy_filing_fallback_cas_02a3() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        let key = "issues.components.cassy";
        let default = crate::config::DEFAULT_CASSY_ISSUES_REPO;
        for (component, project, note, report_repo, report_source) in [
            (Some(""), Some("example/project"), Some("legacy issues.repo fallback"), "example/project", "issues.repo"),
            (Some("  "), None, Some("issues.repo unset"), default, key),
            (None, Some("example/project"), None, default, key),
            (Some("example/component"), Some("example/project"), None, "example/component", key),
        ] {
            // Raw configuration is the documented legacy opt-out; config set
            // with blank intentionally clears the override instead.
            let mut config = Config::default();
            let issues = config.issues.get_or_insert_with(Default::default);
            issues.repo = project.map(str::to_string);
            issues.components.get_or_insert_with(Default::default).cassy = component.map(str::to_string);
            config.save(dir.path()).unwrap();
            let before = std::fs::read(dir.path().join("config.toml")).unwrap();
            let config = Config::load(dir.path()).unwrap();
            let value = config.get_resolved(key, dir.path()).unwrap();
            let (scalar, explanation) = get_output(&config, key, &value, false).unwrap();
            // pin: config get scalars are consumed by shell substitutions.
            assert_eq!(scalar, component.filter(|value| !value.trim().is_empty()).unwrap_or(default));
            match note {
                Some(expected) => assert!(explanation.is_some_and(|text| text.contains(expected)), "blank opt-out lost: {explanation:?}"),
                None => assert_eq!(explanation, None),
            }
            let (document, stderr) = get_output(&config, key, &value, true).unwrap();
            let document: serde_json::Value = serde_json::from_str(&document).unwrap();
            assert!(stderr.is_none());
            assert_eq!(document["value"], scalar);
            if note.is_some() {
                assert_eq!(document["raw_blank"], true);
                assert_eq!(document["report_repo"], report_repo);
                assert_eq!(document["report_source"], report_source);
            } else {
                assert!(document.get("raw_blank").is_none());
            }
            assert_eq!(std::fs::read(dir.path().join("config.toml")).unwrap(), before);
        }
    }
}
