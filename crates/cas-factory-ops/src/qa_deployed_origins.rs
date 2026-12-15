//! cas-f426: `qa.deployed_origins` entries, exact or per-deployment patterns.
//!
//! An entry is an exact origin (`https://app.example.com`) or a pattern
//! whose leftmost host label holds one `*`, such as Vercel's per-deployment
//! hosts `https://app-*-team.vercel.app`. The `*` matches one or more
//! letters, digits or hyphens inside that label, never a dot, so a pattern
//! cannot reach another domain. A pattern still needs literal text in its
//! wildcard label and at least three labels: `https://*.vercel.app` would
//! admit every Vercel project and is refused.

use super::{is_local_origin, url_origin};

pub use crate::config::meta::values::{VERCEL_PATTERN_EXAMPLE, normalize_deployed_origin as normalize};

/// Whether the normalised `origin` is admitted by any configured entry.
pub fn allows(configured: &[String], origin: &str) -> bool {
    let Some(origin) = url_origin(origin) else {
        return false;
    };
    configured
        .iter()
        .filter_map(|entry| normalize(entry).ok())
        .any(|entry| matches_entry(&entry, &origin))
}

fn matches_entry(entry: &str, origin: &str) -> bool {
    let Some((prefix, suffix)) = entry.split_once('*') else {
        return entry == origin;
    };
    origin.len() > prefix.len() + suffix.len()
        && origin.starts_with(prefix)
        && origin.ends_with(suffix)
        && origin[prefix.len()..origin.len() - suffix.len()]
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
}

/// Host of an entry, with the `*` kept, for host guards.
pub fn host(entry: &str) -> Option<String> {
    let normalized = normalize(entry).ok()?;
    let authority = normalized.split_once("://")?.1;
    Some(
        authority
            .rsplit_once(':')
            .map_or(authority, |(host, _)| host)
            .to_string(),
    )
}

/// How to satisfy the gate from a deployment when no local build can sign in.
pub fn setup_hint(configured: &[String]) -> String {
    let declare =
        "declare `deployed` in bundle.json (origin, reason, deployed_sha, deployment_proof)";
    if configured.is_empty() {
        format!(
            "No local build that can sign in? Walk the deployment instead: a supervisor runs `cas config set qa.deployed_origins <origin>[,<origin>]` in this project (qa.deployed_origins is empty; per-deployment hosts take a pattern such as {VERCEL_PATTERN_EXAMPLE}), then {declare}"
        )
    } else {
        format!(
            "No local build that can sign in? Walk a configured deployment (qa.deployed_origins: {}) and {declare}",
            configured.join(", ")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn per_deployment_patterns_admit_one_label_only_cas_f426() {
        let configured =
            vec![normalize("https://pulse-card-frontend-*-richards-llc.vercel.app/").unwrap()];
        assert_eq!(
            configured[0],
            "https://pulse-card-frontend-*-richards-llc.vercel.app"
        );
        assert!(allows(
            &configured,
            "https://pulse-card-frontend-bzrfqei28-richards-llc.vercel.app/admin"
        ));
        for refused in [
            "https://evil.com/x.pulse-card-frontend-a-richards-llc.vercel.app",
            "https://pulse-card-frontend-a.b-richards-llc.vercel.app",
            "https://pulse-card-frontend--richards-llc.vercel.app",
            "http://pulse-card-frontend-a-richards-llc.vercel.app",
            "https://other-a-richards-llc.vercel.app",
        ] {
            assert!(!allows(&configured, refused), "{refused}");
        }
        for invalid in [
            "https://*.vercel.app",
            "https://app.*-team.vercel.app",
            "https://a-*-*.team.vercel.app",
            "https://app-*-team.vercel.app/path",
            "ftp://app-*-team.vercel.app",
            "https://app-*-team.qa.localhost",
        ] {
            assert!(normalize(invalid).is_err(), "{invalid}");
        }
    }
}
