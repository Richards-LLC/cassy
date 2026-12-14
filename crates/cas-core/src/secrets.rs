//! Pattern detection for credentials in shared text.

/// Credential shapes an authenticated run can leak into its artifacts.
fn secret_patterns() -> &'static [(&'static str, regex::Regex)] {
    static PATTERNS: std::sync::OnceLock<Vec<(&'static str, regex::Regex)>> =
        std::sync::OnceLock::new();
    PATTERNS.get_or_init(|| {
        [
            (
                "a JSON web token",
                r"eyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}",
            ),
            ("a bearer token", r"(?i)\bbearer\s+[A-Za-z0-9._~+/=-]{16,}"),
            (
                "an API token",
                r"\b(?:gh[pousr]_[A-Za-z0-9]{20,}|sk[_-](?:live|test)[_-][A-Za-z0-9]{10,}|xox[abpr]-[A-Za-z0-9-]{10,})",
            ),
            (
                "a cookie or authorization header value",
                r#"(?i)"name"\s*:\s*"(?:cookie|set-cookie|authorization)"\s*,\s*"value"\s*:\s*(?P<json_value>"(?:\\.|[^"\\])*")"#,
            ),
            (
                "a cookie or authorization header value",
                r"(?im)^[\t ]*(?:cookie|set-cookie|authorization)[\t ]*:[\t ]*(?P<header_value>[^\r\n]*)",
            ),
            (
                "a saved browser storage state (cookies)",
                r#""cookies"\s*:\s*\[(?P<cookie_values>(?:[^"\]]|"(?:\\.|[^"\\])*")*)"#,
            ),
        ]
        .into_iter()
        .map(|(kind, pattern)| (kind, regex::Regex::new(pattern).expect("secret pattern")))
        .collect()
    })
}

/// Return the kind of the first matching credential pattern without exposing the value.
pub fn first_secret(text: &str) -> Option<&'static str> {
    secret_patterns()
        .iter()
        .find(|(_, pattern)| {
            pattern.captures_iter(text).any(|captures| {
                if let Some(value) = captures.name("json_value") {
                    json_value_has_secret(value.as_str())
                } else if let Some(value) = captures.name("header_value") {
                    // HTTP optional whitespace is outside the header value.
                    value_has_secret(value.as_str().trim_matches([' ', '\t']))
                } else if let Some(values) = captures.name("cookie_values") {
                    static VALUES: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
                    VALUES
                        .get_or_init(|| {
                            regex::Regex::new(r#""value"\s*:\s*("(?:\\.|[^"\\])*")"#)
                                .expect("cookie value pattern")
                        })
                        .captures_iter(values.as_str())
                        .any(|value| json_value_has_secret(&value[1]))
                } else {
                    // JWT, bearer and API token detection has no exemptions.
                    true
                }
            })
        })
        .map(|(kind, _)| *kind)
}

fn value_has_secret(value: &str) -> bool {
    value.chars().count() >= 8
        && !matches!(value, "REDACTED" | "[REDACTED]" | "<redacted>" | "***" | "")
}

fn json_value_has_secret(quoted_value: &str) -> bool {
    match serde_json::from_str::<String>(quoted_value) {
        Ok(value) => value_has_secret(&value),
        // Malformed JSON must not turn into a redaction exemption.
        Err(_) => quoted_value.trim_matches('"').chars().count() >= 8,
    }
}
