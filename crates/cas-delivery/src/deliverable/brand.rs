//! `brand`: the project's tokens, type and mark for a deliverable.
//!
//! Resolution lives in the embedded `assets/brand.py`; see its docstring for
//! the document-deliverable order (`brand-guide/README.md` +
//! `brand-guide/DESIGN.md`, PROFILE, SOW DELIVERY, nearest-surface DESIGN.md,
//! root, single nested, `inherits:`; CSS sources before design-spec value
//! keys). Renderers leave [`STYLE_MARKER`] and [`MARK_MARKER`] in their HTML
//! and [`Brand::fill`] replaces them.

use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::asset::{Asset, Workspace};
use super::{Audience, Finding, Receipt, UsageError};

const SCRIPT: Asset = Asset {
    path: "brand.py",
    content: include_str!("assets/brand.py"),
};
const DEFAULT_TOKENS: &str = "skills/design-spec/references/design-tokens.json";
const TIMEOUT: Duration = Duration::from_secs(60);

/// Where a renderer's `<style>` takes the brand CSS.
pub const STYLE_MARKER: &str = "/*cas:brand*/";
/// Where a renderer's lockup takes the brand mark.
pub const MARK_MARKER: &str = "<!--cas:brand-mark-->";

#[derive(Debug, Clone)]
pub struct BrandRequest {
    pub root: PathBuf,
    pub audience: Audience,
    /// A file or directory the deliverable shows; its nearest DESIGN.md wins.
    pub surface: Option<PathBuf>,
    /// An explicit brand-guide directory (e.g. private artifact suite) used ahead of `<root>/brand-guide`.
    pub brand_guide: Option<PathBuf>,
    /// An explicit design-tokens JSON override (not allowed over a customer brand-guide).
    pub tokens: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrandReceipt {
    pub schema: String,
    pub audience: Audience,
    pub root: String,
    /// Target project name resolved from `.cas/config.toml`, DESIGN.md, PROFILE.md, or root dir.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// tokens | design-md-css | design-md-values | design-tokens-json | defaults;
    /// absent when a finding refused the brand.
    pub source: Option<String>,
    /// The target repo's document brand guide (`brand-guide/README.md`: path, revision).
    #[serde(default)]
    pub guide: Option<Value>,
    /// The DESIGN.md worn: path, revision, how it was found, its inherits chain.
    pub design: Option<Value>,
    pub tokens: Option<Value>,
    /// Display, body and mono stacks, naming the fallback when no face is local.
    #[serde(rename = "type")]
    pub type_: Option<Value>,
    pub mark: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub css_out: Option<String>,
    #[serde(default)]
    pub css_bytes: usize,
    pub warnings: Vec<String>,
    pub findings: Vec<Finding>,
}

impl Receipt for BrandReceipt {
    fn findings(&self) -> &[Finding] {
        &self.findings
    }
    fn warnings(&self) -> &[String] {
        &self.warnings
    }
}

fn versioned_line(entry: &Value) -> Option<String> {
    let path = entry.get("path")?.as_str()?;
    let dirty = entry.get("dirty").and_then(Value::as_bool).unwrap_or(false);
    if !dirty
        && let Some(revision) = entry.get("revision").and_then(Value::as_str)
    {
        return Some(format!("{path}@{revision}"));
    }
    if let Some(digest) = entry.get("digest").and_then(Value::as_str) {
        return Some(format!("{path}@{digest}"));
    }
    Some(format!("{path}@uncommitted"))
}

impl BrandReceipt {
    /// `path@revision` (or `@sha256:...` for external suites or dirty working-tree files)
    /// of the resolved `brand-guide/README.md`.
    pub fn guide_line(&self) -> Option<String> {
        versioned_line(self.guide.as_ref()?)
    }

    /// `path@revision` (or `@sha256:...` for external suites or dirty working-tree files)
    /// of the DESIGN.md worn, the line a task records.
    pub fn design_line(&self) -> Option<String> {
        versioned_line(self.design.as_ref()?)
    }
}

/// A resolved brand: the receipt plus the CSS and mark it describes.
#[derive(Debug, Clone)]
pub struct Brand {
    pub receipt: BrandReceipt,
    css: Option<String>,
    mark_uri: Option<String>,
}

#[derive(Deserialize)]
struct ScriptOutput {
    receipt: BrandReceipt,
    css: Option<String>,
    mark_uri: Option<String>,
}

pub fn resolve(request: &BrandRequest) -> anyhow::Result<Brand> {
    if !request.root.is_dir() {
        return Err(UsageError(format!(
            "--root {} is not a directory",
            request.root.display()
        ))
        .into());
    }
    if let Some(guide) = &request.brand_guide
        && !guide.is_dir()
    {
        return Err(UsageError(format!("--brand-guide {} is not a directory", guide.display())).into());
    }
    if let Some(tokens) = &request.tokens
        && !tokens.is_file()
    {
        return Err(UsageError(format!("--tokens {} does not exist", tokens.display())).into());
    }
    let workspace = Workspace::materialize(&[
        SCRIPT,
        Asset::builtin(DEFAULT_TOKENS, "default-tokens.json")?,
    ])?;
    let mut args: Vec<std::ffi::OsString> = vec![
        "--root".into(),
        request.root.clone().into(),
        "--defaults".into(),
        workspace.path("default-tokens.json").into(),
        "--audience".into(),
        request.audience.as_str().into(),
        // GH #2152: the roles the report close gate requires, from its one list.
        "--required-roles".into(),
        super::report_quality::BRAND_TOKENS.join(",").into(),
    ];
    if let Some(guide) = &request.brand_guide {
        args.extend(["--brand-guide".into(), std::path::absolute(guide)?.into()]);
    }
    if let Some(tokens) = &request.tokens {
        args.extend(["--tokens".into(), std::path::absolute(tokens)?.into()]);
    }
    if let Some(surface) = &request.surface {
        args.extend(["--surface".into(), surface.clone().into()]);
    }
    let output = workspace.python(SCRIPT.path, args, &request.root, TIMEOUT)?;
    let parsed: ScriptOutput = serde_json::from_value(output)
        .map_err(|error| UsageError(format!("brand: unreadable resolver output: {error}")))?;
    let mut receipt = parsed.receipt;
    receipt.css_bytes = parsed.css.as_deref().map_or(0, str::len);
    Ok(Brand {
        receipt,
        css: parsed.css,
        mark_uri: parsed.mark_uri,
    })
}

impl Brand {
    /// The resolved CSS; `None` when a finding refused the brand.
    pub fn css(&self) -> Option<&str> {
        self.css.as_deref()
    }

    /// Replace a renderer's brand markers with this brand's CSS and mark.
    pub fn fill(&self, html: &str) -> anyhow::Result<String> {
        let css = self.css().ok_or_else(|| {
            let reasons: Vec<&str> = self
                .receipt
                .findings
                .iter()
                .map(|f| f.message.as_str())
                .collect();
            anyhow::anyhow!("no brand to fill: {}", reasons.join("; "))
        })?;
        if html.matches(STYLE_MARKER).count() != 1 || html.matches(MARK_MARKER).count() > 1 {
            anyhow::bail!(
                "HTML needs exactly one {STYLE_MARKER} brand marker and at most one {MARK_MARKER}"
            );
        }
        let mark = self
            .mark_uri
            .as_deref()
            .map(|uri| format!(r#"<img class="mark" src="{uri}" alt="" width="32" height="32">"#))
            .unwrap_or_default();
        // Mark first: brand CSS that happened to hold the mark marker's text
        // must not receive the logo.
        Ok(html
            .replacen(MARK_MARKER, &mark, 1)
            .replacen(STYLE_MARKER, css, 1))
    }
}
