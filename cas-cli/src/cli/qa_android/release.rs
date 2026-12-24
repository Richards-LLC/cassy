//! Release hygiene: test-only flags belong in debug source sets and blocks.

use super::lease::{Sdk, run};
use crate::bounded_process::Command;
use anyhow::{Context, Result, ensure};
use regex::Regex;
use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

/// Rules by ID, for the text that is left once comments and debug-only blocks are blanked.
fn rules() -> Vec<(Regex, &'static str)> {
    // `name = true`, `name: true`, `"name", "true"`, `name="true"`, `name(true)`, `name">true`
    const ON: &str = r#"["'\]]*\s*(?::\s*Boolean\s*)?[=,:(>]*\s*\\?["']?true\b"#;
    const GUARD: &str = "(?:biometric|fingerprint|screenshot|screen_?capture|flag_?secure|secure_?(?:flag|screen|window))";
    const OFF: &str = "(?:bypass|disable|skip|allow|mock|fake)";
    [
        (format!(r"(?i)\b(?:is)?debuggable(?:\.set)?{ON}"), "debuggable"),
        (format!(r"(?i)\w*cleartext\w*{ON}"), "cleartext"),
        (format!(r"(?i)\btestOnly{ON}"), "test-only"),
        (format!(r"(?i)\w*(?:{OFF}\w*{GUARD}|{GUARD}\w*{OFF})\w*{ON}"), "security-bypass"),
        (r"clearFlags\([^)]*FLAG_SECURE".into(), "flag-secure-cleared"),
        (r#"<certificates[^>]*src="user""#.into(), "user-ca"),
        (r"\binitWith\b.*\bdebug\b".into(), "release-inits-from-debug"),
        (r"src/(?:debug|androidTest)\b".into(), "debug-source-in-release"),
    ].into_iter().map(|(pattern, why)| (Regex::new(&pattern).expect("valid rule"), why)).collect()
}

pub fn check(path: &Path) -> Result<Vec<String>> {
    if path.extension().is_some_and(|extension| extension == "apk") {
        return check_apk(path);
    }
    ensure!(path.is_dir(), "{} is neither a project directory nor an .apk", path.display());
    let generated = ["build", ".gradle", ".git", ".cxx", ".cas", "node_modules"];
    let mut files = Vec::new();
    for entry in walkdir::WalkDir::new(path).sort_by_file_name().into_iter().filter_entry(|entry| {
        entry.depth() == 0 || !entry.file_type().is_dir() || !generated.iter().any(|name| entry.file_name() == *name)
    }) {
        let entry = entry?;
        let extension = entry.path().extension().and_then(|extension| extension.to_str()).unwrap_or_default();
        if entry.file_type().is_file() && ["gradle", "kts", "kt", "java", "xml", "properties"].contains(&extension) {
            let source = String::from_utf8_lossy(&std::fs::read(entry.path())?).into_owned();
            files.push((entry.path().strip_prefix(path)?.to_path_buf(), extension.to_owned(), source));
        }
    }
    let is_gradle = |extension: &str| matches!(extension, "gradle" | "kts");
    // A wrong path must not read as a clean project.
    ensure!(files.iter().any(|(_, extension, _)| is_gradle(extension)), "no Gradle build under {}", path.display());

    let mut debug_types = BTreeSet::from(["debug".to_owned(), "profile".to_owned()]);
    let mut texts = Vec::new();
    for (file, extension, source) in &files {
        let text = match extension.as_str() {
            "xml" => blank(source, r"(?s)<!--.*?-->|<debug-overrides.*?</debug-overrides>"),
            "properties" => blank(source, r"(?m)^\s*[#!].*$"),
            _ => blank_blocks(&blank_comments(source), is_gradle(extension), &mut debug_types),
        };
        texts.push((file, text));
    }
    let rules = rules();
    let mut findings = Vec::new();
    for (file, text) in texts.iter().filter(|(file, _)| ships(file, &debug_types)) {
        for (rule, why) in &rules {
            for found in rule.find_iter(text) {
                let line = text[..found.start()].matches('\n').count() + 1;
                findings.push(format!("{}:{line}: {why}: {}", file.display(), found.as_str().trim()));
            }
        }
    }
    Ok(findings)
}

/// Does this file's source set reach a release build?
fn ships(file: &Path, debug_types: &BTreeSet<String>) -> bool {
    let mut parts = file.iter().filter_map(|part| part.to_str());
    if !parts.any(|part| part == "src") {
        return true;
    }
    let set = parts.next().unwrap_or_default();
    // `freeStaging` is the staging build type of the free flavour.
    let of_type = |name: &String| set == name || set.ends_with(&(name[..1].to_uppercase() + &name[1..]));
    !(set.starts_with("test") || set.starts_with("androidTest") || debug_types.iter().any(of_type))
}

/// Blank a span but keep its newlines, so findings keep their line numbers.
fn erase(span: &str) -> String {
    span.chars().map(|c| if c == '\n' { '\n' } else { ' ' }).collect()
}

fn blank(source: &str, pattern: &str) -> String {
    Regex::new(pattern).expect("valid pattern")
        .replace_all(source, |found: &regex::Captures| erase(&found[0])).into_owned()
}

/// Strings match first, so `"https://…"` is not a comment.
fn blank_comments(source: &str) -> String {
    Regex::new(r#"(?s)"(?:\\.|[^"\\\n])*"|'(?:\\.|[^'\\\n])*'|/\*.*?\*/|//[^\n]*"#).expect("valid pattern")
        .replace_all(source, |found: &regex::Captures| {
            if found[0].starts_with('/') { erase(&found[0]) } else { found[0].to_owned() }
        }).into_owned()
}

/// Blank what only a non-release build runs: Gradle blocks for another build
/// type, and code behind a plain `BuildConfig.DEBUG` check.
fn blank_blocks(source: &str, gradle: bool, debug_types: &mut BTreeSet<String>) -> String {
    let mut out = String::with_capacity(source.len());
    // Head of each open block, and whether it is debug-only.
    let mut open: Vec<(String, bool)> = Vec::new();
    let mut statement = String::new();
    let mut quote = None;
    for c in source.chars().chain(['\n']) {
        if let Some(q) = quote {
            statement.push(c);
            if c == q || c == '\n' {
                quote = None;
            }
            continue;
        }
        if !matches!(c, '{' | '}' | ';' | '\n') {
            if matches!(c, '"' | '\'') {
                quote = Some(c);
            }
            statement.push(c);
            continue;
        }
        let hidden = open.iter().any(|(_, debug)| *debug) || (!gradle && debug_check(&statement));
        out.push_str(&if hidden { erase(&statement) } else { statement.clone() });
        out.push(c);
        let head = std::mem::take(&mut statement).trim().to_owned();
        if c == '{' {
            let debug = if gradle { other_build_type(&head, &open, debug_types) } else { debug_check(&head) };
            open.push((head, debug));
        } else if c == '}' {
            open.pop();
        }
    }
    out
}

/// `if (BuildConfig.DEBUG)` alone; a negation or an `||` can still run in release.
fn debug_check(code: &str) -> bool {
    code.contains("BuildConfig.DEBUG") && !code.contains("!BuildConfig.DEBUG") && !code.contains("||")
}

/// Is this Gradle block for a build type other than release? Records the names
/// of custom ones, whose source sets do not ship either.
fn other_build_type(head: &str, open: &[(String, bool)], debug_types: &mut BTreeSet<String>) -> bool {
    let inside = open.last().is_some_and(|(outer, _)| outer == "buildTypes");
    if let Some(declared) = head.strip_prefix("buildTypes.").or(inside.then_some(head)) {
        // `create("staging")` names its type in quotes; `staging` and `val staging by creating` do not.
        let name = [r#"["']([\w-]+)["']"#, r"^(?:val\s+)?(\w+)"].iter()
            .find_map(|pattern| Regex::new(pattern).expect("valid pattern").captures(declared)?.get(1))
            .map_or("", |name| name.as_str());
        // `all { }` and `configureEach { }` include release.
        if ["release", "all", "each", "configureEach", ""].contains(&name) {
            return false;
        }
        debug_types.insert(name.to_owned());
        return true;
    }
    Regex::new(r"\b(?:debug|androidTest|test)\b").expect("valid pattern").is_match(head)
}

/// The merged manifest and network security config that actually shipped.
fn check_apk(apk: &Path) -> Result<Vec<String>> {
    ensure!(apk.is_file(), "{} does not exist", apk.display());
    let aapt2 = Sdk::find()?.aapt2()?;
    let dump = |args: &[&str]| -> Result<String> {
        let out = run(Command::new(&aapt2).arg("dump").args(args).arg(apk), Duration::from_secs(60))?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    };
    let manifest = dump(&["xmltree", "--file", "AndroidManifest.xml"])?;
    ensure!(manifest.contains("E: manifest"), "{} has no readable manifest", apk.display());
    let mut findings: Vec<String> = Regex::new(r"(debuggable|usesCleartextTraffic|testOnly)\(0x[0-9a-f]+\)=true")?
        .captures_iter(&manifest).map(|found| format!("AndroidManifest.xml: {}", match &found[1] {
            "usesCleartextTraffic" => "cleartext",
            "testOnly" => "test-only",
            other => other,
        })).collect();
    let Some(id) = Regex::new(r"networkSecurityConfig\(0x[0-9a-f]+\)=@(0x[0-9a-f]+)")?.captures(&manifest) else {
        return Ok(findings);
    };
    let resources = dump(&["resources"])?;
    let entry = format!("resource {} ", &id[1]);
    let configs: Vec<&str> = resources.lines().skip_while(|line| !line.contains(&entry)).skip(1)
        .take_while(|line| !line.trim_start().starts_with("resource "))
        .filter_map(|line| line.split_once("(file) ")?.1.split(' ').next()).collect();
    ensure!(!configs.is_empty(), "network security config {} is not in the package", &id[1]);
    for file in configs {
        let config = dump(&["xmltree", "--file", file]).with_context(|| format!("read {file}"))?;
        // Indentation of the debug-overrides element being skipped.
        let mut skipping = None;
        for line in config.lines() {
            let indent = line.len() - line.trim_start().len();
            if skipping.is_some_and(|outer| indent <= outer) {
                skipping = None;
            }
            if line.contains("E: debug-overrides") {
                skipping = Some(indent);
            }
            if skipping.is_some() {
                continue;
            }
            if line.contains("cleartextTrafficPermitted") && line.contains("true") {
                findings.push(format!("{file}: cleartext"));
            }
            if line.contains("A: src=\"user\"") {
                findings.push(format!("{file}: user-ca"));
            }
        }
    }
    Ok(findings)
}
