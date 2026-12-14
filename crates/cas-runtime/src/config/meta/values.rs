//! Value parsing shared by config and its consumers.

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::config::Config;

const MAX_AFTER: Duration = Duration::from_secs(30 * 24 * 3600);

/// When a saved secret is removed. `Keep` is the default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoDelete {
    Keep,
    AfterUse,
    After { secs: u64 },
}

impl AutoDelete {
    /// `off`/`keep`, `after_use`, or a duration such as `30m`, `1h` or `7d`
    /// (one minute to thirty days).
    pub fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        match value {
            "" | "off" | "keep" => return Some(Self::Keep),
            "after_use" => return Some(Self::AfterUse),
            _ => {}
        }
        let (digits, unit) = value.split_at(value.len().checked_sub(1)?);
        let count: u64 = digits.parse().ok().filter(|count| *count > 0)?;
        let secs = count.checked_mul(match unit {
            "m" => 60,
            "h" => 3600,
            "d" => 86_400,
            _ => return None,
        })?;
        (secs <= MAX_AFTER.as_secs()).then_some(Self::After { secs })
    }

    /// The wire and config spelling, `None` for keep.
    pub fn label(self) -> Option<String> {
        match self {
            Self::Keep => None,
            Self::AfterUse => Some("after_use".into()),
            Self::After { secs } if secs % 86_400 == 0 => Some(format!("{}d", secs / 86_400)),
            Self::After { secs } if secs % 3600 == 0 => Some(format!("{}h", secs / 3600)),
            Self::After { secs } => Some(format!("{}m", secs / 60)),
        }
    }

    /// The project's `secrets.auto_delete`, else keep.
    pub fn project_default(cas_dir: &Path) -> Self {
        crate::config::Config::load(cas_dir)
            .ok()
            .and_then(|config| config.secrets)
            .and_then(|secrets| secrets.auto_delete)
            .and_then(|value| Self::parse(&value))
            .unwrap_or(Self::Keep)
    }

    /// How the supervisor's reply states it.
    pub fn sentence(self) -> Option<String> {
        match self {
            Self::Keep => None,
            Self::AfterUse => Some(
                "It is deleted once you confirm you have used it: reply to this message \
                 (in_reply_to=its notification id) when you are done with it."
                    .into(),
            ),
            Self::After { .. } => Some(format!(
                "It is deleted {} after saving; read it before then.",
                self.label().unwrap_or_default()
            )),
        }
    }
}

/// `scheme://host[:port]` of a URL, lower-cased, or `None` if it is not an
/// http(s) URL with a host.
pub fn url_origin(target: &str) -> Option<String> {
    let parsed = url::Url::parse(target.trim()).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    parsed.host_str()?;
    Some(parsed.origin().ascii_serialization().to_ascii_lowercase())
}

/// Whether a visual-QA target is a local build: loopback or unspecified
/// hosts, `*.localhost`, a `file:` page, or a bare path (visual-qa.mjs opens
/// a target without `scheme://` as a local file). A production or other
/// remote origin serves whatever is deployed there, not the delivered commit.
pub fn is_local_origin(target: &str) -> bool {
    let target = target.trim();
    if !target.contains("://") {
        return !target.is_empty();
    }
    let Ok(parsed) = url::Url::parse(target) else {
        return false;
    };
    match parsed.scheme() {
        "file" => true,
        "http" | "https" => match parsed.host() {
            Some(url::Host::Domain(domain)) => {
                let domain = domain.trim_end_matches('.').to_ascii_lowercase();
                domain == "localhost" || domain.ends_with(".localhost")
            }
            Some(url::Host::Ipv4(ip)) => ip.is_loopback() || ip.is_unspecified(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback() || ip.is_unspecified(),
            None => false,
        },
        _ => false,
    }
}

/// The Vercel shape shown in refusals; projects substitute their own names.
pub const VERCEL_PATTERN_EXAMPLE: &str = "https://<project>-*-<team>.vercel.app";

/// Validate and normalise one configured entry.
pub fn normalize_deployed_origin(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    if !raw.contains('*') {
        let origin = url_origin(raw).ok_or_else(|| format!("{raw:?} is not an http(s) origin"))?;
        if is_local_origin(&origin) {
            return Err(format!(
                "{origin} is local; a local build needs no deployed origin"
            ));
        }
        return Ok(origin);
    }
    let lowered = raw.to_ascii_lowercase();
    let (scheme, rest) = lowered
        .split_once("://")
        .filter(|(scheme, _)| matches!(*scheme, "http" | "https"))
        .ok_or_else(|| format!("{raw:?} is not an http(s) origin pattern"))?;
    let authority = rest.strip_suffix('/').unwrap_or(rest);
    if authority.contains(['/', '?', '#', '@']) {
        return Err(format!(
            "{raw:?} is not an origin pattern: give scheme and host only, like {VERCEL_PATTERN_EXAMPLE}"
        ));
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    let labels: Vec<&str> = host.split('.').collect();
    let wildcard_ok = labels.len() >= 3
        && labels[0].matches('*').count() == 1
        && labels[0] != "*"
        && labels[1..].iter().all(|label| !label.contains('*'))
        && labels.iter().all(|label| {
            !label.is_empty()
                && label
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '*')
        });
    if !wildcard_ok || host.ends_with(".localhost") {
        return Err(format!(
            "{raw:?}: a pattern takes one `*` inside the leftmost host label, beside literal text, on a remote host of three or more labels, like {VERCEL_PATTERN_EXAMPLE}"
        ));
    }
    let port = match port {
        None => None,
        Some(port) => {
            let number: u16 = port
                .parse()
                .map_err(|_| format!("{raw:?} has an invalid port"))?;
            let default = if scheme == "https" { 443 } else { 80 };
            (number != default).then_some(number)
        }
    };
    Ok(match port {
        Some(port) => format!("{scheme}://{host}:{port}"),
        None => format!("{scheme}://{host}"),
    })
}

pub const FIXY_DEFAULT_BASE_URL: &str = "https://fixyrs-backend.vercel.app/api/v1/integration";

/// `fixy.base_url`, else the production integration API.
pub fn fixy_base_url(config: &Config) -> String {
    config
        .fixy
        .as_ref()
        .and_then(|fixy| fixy.base_url.clone())
        .unwrap_or_else(|| FIXY_DEFAULT_BASE_URL.to_owned())
}

/// The key travels with every request, so plain HTTP is refused except
/// on this machine.
pub fn check_fixy_base_url(base: &str) -> anyhow::Result<url::Url> {
    let url = url::Url::parse(base.trim().trim_end_matches('/'))?;
    anyhow::ensure!(
        is_secure_fixy_url(&url),
        "Fixy base URL must use https (http only on localhost): {base}"
    );
    Ok(url)
}

/// https, or http on this machine.
pub fn is_secure_fixy_url(url: &url::Url) -> bool {
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    !url.cannot_be_a_base() && (url.scheme() == "https" || (url.scheme() == "http" && local))
}
