use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{
    MAX_CHECK_PACKAGES, cargo_selection, named_filter, package_selector, valid_package,
};

/// The compile target of a capped `cargo check` invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CheckTarget {
    Lib,
    Tests,
}

impl CheckTarget {
    pub fn as_arg(self) -> &'static str {
        match self {
            Self::Lib => "--lib",
            Self::Tests => "--tests",
        }
    }
}

/// The Cargo target executed by a capped `cargo nextest run` invocation.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "name", rename_all = "kebab-case")]
pub enum TestTarget {
    Lib,
    Test(String),
    AllTargets,
}

impl TestTarget {
    pub fn harness(&self) -> Option<&str> {
        match self {
            Self::Test(harness) => Some(harness.as_str()),
            Self::Lib | Self::AllTargets => None,
        }
    }

    pub fn display_arg(&self) -> String {
        match self {
            Self::Lib => "--lib".to_owned(),
            Self::Test(harness) => format!("--test {harness}"),
            Self::AllTargets => "all-targets (crate)".to_owned(),
        }
    }
}

/// One validated worker-check Cargo selection, parsed once and used as the
/// single source of truth for Cargo argv, receipt keying and audit output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Selection {
    Check {
        package: String,
        target: CheckTarget,
        #[serde(default)]
        no_default_features: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace: Option<PathBuf>,
    },
    Test {
        package: String,
        target: TestTarget,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        filter: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace: Option<PathBuf>,
    },
}

/// Parsed worker-check Cargo invocation: either one compile check or one or
/// more test selections of distinct targets joined by `--and`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ParsedInvocation {
    Check(Selection),
    Tests(Vec<Selection>),
}

impl Selection {
    pub fn parse(args: &[String]) -> Option<Self> {
        let (args, _) = cargo_selection(args)?;
        parse_check(args).or_else(|| parse_test(args))
    }

    pub(super) fn parse_invocation(args: &[String]) -> Option<(ParsedInvocation, Option<&Path>)> {
        let (inner, manifest) = cargo_selection(args)?;
        if let Some(check) = parse_check(inner) {
            return Some((ParsedInvocation::Check(check), manifest));
        }
        let segments: Vec<&[String]> = inner.split(|arg| arg == "--and").collect();
        if segments.len() == 1 {
            return parse_test(segments[0]).map(|test| (ParsedInvocation::Tests(vec![test]), manifest));
        }
        let mut targets = BTreeSet::new();
        let mut tests = Vec::with_capacity(segments.len());
        for segment in segments {
            if segment.iter().any(|arg| arg == "--manifest-path") {
                return None;
            }
            let test = parse_test(segment)?;
            if test.filter().is_none() {
                return None;
            }
            // One receipt and one log per test binary.
            if !targets.insert((package_selector(test.package())?.0.to_owned(), test.harness().map(str::to_owned))) {
                return None;
            }
            tests.push(test);
        }
        Some((ParsedInvocation::Tests(tests), manifest))
    }

    pub fn with_workspace(mut self, workspace: Option<PathBuf>) -> Self {
        match &mut self {
            Self::Check { workspace: slot, .. } | Self::Test { workspace: slot, .. } => {
                *slot = workspace;
            }
        }
        self
    }

    /// Return the whole-crate `Selection` executed when a test run widens.
    pub fn widen(&self) -> Self {
        match self {
            Self::Test { package, workspace, .. } => Self::Test {
                package: package.clone(),
                target: TestTarget::AllTargets,
                filter: None,
                workspace: workspace.clone(),
            },
            Self::Check { .. } => self.clone(),
        }
    }

    /// Build the exact Cargo selection argv executed by the runner.
    pub fn cargo_args(&self) -> Vec<String> {
        match self {
            Self::Check { package, target, no_default_features, .. } => {
                let mut args = vec![
                    "check".to_owned(),
                    "-p".to_owned(),
                    package.clone(),
                    target.as_arg().to_owned(),
                ];
                if *no_default_features {
                    args.push("--no-default-features".to_owned());
                }
                args
            }
            Self::Test { package, target, filter, .. } => {
                let mut args = vec![
                    "nextest".to_owned(),
                    "run".to_owned(),
                    "-p".to_owned(),
                    package.clone(),
                ];
                match target {
                    TestTarget::Lib => args.push("--lib".to_owned()),
                    TestTarget::Test(harness) => {
                        args.push("--test".to_owned());
                        args.push(harness.clone());
                    }
                    TestTarget::AllTargets => {}
                }
                if let Some(filter) = filter {
                    args.push("-E".to_owned());
                    args.push(filter.clone());
                }
                args
            }
        }
    }

    pub fn package(&self) -> &str {
        match self {
            Self::Check { package, .. } | Self::Test { package, .. } => package,
        }
    }

    pub fn test_target(&self) -> Option<&TestTarget> {
        match self {
            Self::Test { target, .. } => Some(target),
            Self::Check { .. } => None,
        }
    }

    pub fn harness(&self) -> Option<&str> {
        self.test_target().and_then(TestTarget::harness)
    }

    pub fn filter(&self) -> Option<&str> {
        match self {
            Self::Test { filter, .. } => filter.as_deref(),
            Self::Check { .. } => None,
        }
    }

    pub fn display_selection(&self) -> String {
        match self {
            Self::Check { target, .. } => target.as_arg().to_owned(),
            Self::Test { target, filter, .. } => match filter {
                Some(filter) => format!("{} {filter}", target.display_arg()),
                None => target.display_arg(),
            },
        }
    }
}

fn parse_check(args: &[String]) -> Option<Selection> {
    let mut packages = Vec::new();
    let mut target = None;
    let mut no_default_features = false;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "-p" if packages.len() < MAX_CHECK_PACKAGES
                && args.get(index + 1).is_some_and(|arg| valid_package(arg)) =>
            {
                packages.push(args[index + 1].clone());
                index += 2;
            }
            "--lib" if target.is_none() => {
                target = Some(CheckTarget::Lib);
                index += 1;
            }
            "--tests" if target.is_none() => {
                target = Some(CheckTarget::Tests);
                index += 1;
            }
            "--no-default-features" if !no_default_features => {
                no_default_features = true;
                index += 1;
            }
            _ => return None,
        }
    }
    let target = target?;
    let package = packages.into_iter().next()?;
    (!no_default_features || target == CheckTarget::Lib).then_some(Selection::Check {
        package,
        target,
        no_default_features,
        workspace: None,
    })
}

fn parse_test(args: &[String]) -> Option<Selection> {
    if args.get(..3)? != ["nextest", "run", "-p"] {
        return None;
    }
    let package = args.get(3)?.clone();
    if package_selector(&package).is_none() {
        return None;
    }
    if args.get(4..) == Some(&["--all-targets".to_owned()][..]) {
        return Some(Selection::Test {
            package,
            target: TestTarget::AllTargets,
            filter: None,
            workspace: None,
        });
    }
    let mut index = 4;
    let target = match args.get(index)?.as_str() {
        "--lib" => {
            index += 1;
            TestTarget::Lib
        }
        "--test" => {
            let name = args.get(index + 1)?;
            if !valid_package(name) {
                return None;
            }
            index += 2;
            TestTarget::Test(name.clone())
        }
        _ => TestTarget::Lib,
    };
    if args.get(index)? != "-E" || args.len() != index + 2 {
        return None;
    }
    let filter = args[index + 1].clone();
    named_filter(&filter).then_some(Selection::Test {
        package,
        target,
        filter: Some(filter),
        workspace: None,
    })
}
