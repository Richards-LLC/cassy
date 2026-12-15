//! Bounded diagnostic receipts for Cloud requests.
//!
//! Only the local tracing sink receives these; never a URL, payload, token or
//! entity identity.

use std::time::{Duration, Instant};

/// Diagnostic correlation, never an idempotency or ownership key. Keep the
/// cross-repo header contract here so Cloud alignment is a one-line change.
pub const ATTEMPT_ID_HEADER: &str = "X-Cassy-Attempt-Id";
const RESPONSE_REQUEST_ID_HEADERS: [&str; 3] = ["X-Cas-Request-Id", "X-Request-Id", "cf-ray"];

/// One explicit application dispatch, including any opaque ureq wire retries.
/// Only the existing local tracing sink receives these bounded receipts.
pub struct RequestAttempt {
    pub id: String,
    started: Instant,
    mutation: bool,
}

/// Also used by custom Cloud agents without changing their transport policies.
pub struct TraceCloudMutation;

impl ureq::Middleware for TraceCloudMutation {
    fn handle(
        &self,
        request: ureq::Request,
        next: ureq::MiddlewareNext,
    ) -> Result<ureq::Response, ureq::Error> {
        if !matches!(request.method(), "POST" | "PUT" | "PATCH" | "DELETE") {
            return next.handle(request);
        }
        let attempt = RequestAttempt {
            id: request.header(ATTEMPT_ID_HEADER)
                .map(str::to_owned)
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            started: Instant::now(),
            mutation: true,
        };
        // Never include a URL, payload, token or entity identity in receipts.
        tracing::info!(target: "cas::cloud::request", phase = "pre_dispatch",
            attempt_id = %attempt.id, method = request.method(), route = "cloud mutation");
        let response = next.handle(request.set(ATTEMPT_ID_HEADER, &attempt.id));
        attempt.response(&response);
        response
    }
}

impl RequestAttempt {
    pub fn new(
        method: &'static str,
        route: &'static str,
        budget: Duration,
        page: Option<usize>,
        cursor: bool,
    ) -> Self {
        let attempt = Self {
            id: uuid::Uuid::new_v4().to_string(),
            started: Instant::now(),
            mutation: method == "POST",
        };
        // This happens before call/send_json, hence before the SDK resolves DNS.
        tracing::info!(
            target: "cas::cloud::request", phase = "pre_dispatch",
            attempt_id = %attempt.id, method, route,
            utc_start = %chrono::Utc::now().to_rfc3339(),
            budget_ms = millis(budget), page, cursor,
            dns_connect_tls_ttfb = "unknown",
        );
        attempt
    }

    pub fn response(&self, result: &Result<ureq::Response, ureq::Error>) {
        let response = match result {
            Ok(response) | Err(ureq::Error::Status(_, response)) => response,
            Err(ureq::Error::Transport(error)) => {
                // A missing response cannot prove that a claim was not applied.
                // Log only the SDK's enum, never its URL-bearing error Display.
                tracing::warn!(
                    target: "cas::cloud::request", phase = "transport_error",
                    attempt_id = %self.id, elapsed_ms = millis(self.started.elapsed()),
                    error_kind = ?error.kind(),
                    mutation_outcome = if self.mutation { "unknown" } else { "not_applicable" },
                    dns_connect_tls_ttfb = "unknown",
                );
                return;
            }
        };
        let request_id = RESPONSE_REQUEST_ID_HEADERS
            .iter()
            .find_map(|name| bounded_response_id(response.header(name)));
        tracing::info!(
            target: "cas::cloud::request", phase = "response_headers",
            attempt_id = %self.id, status = response.status(),
            elapsed_ms = millis(self.started.elapsed()),
            request_id = request_id.unwrap_or("unavailable"),
            vercel_id = bounded_response_id(response.header("x-vercel-id")).unwrap_or("unavailable"),
            dns_connect_tls_ttfb = "unknown",
        );
    }

    pub fn read_body<T>(&self, read: impl FnOnce() -> std::io::Result<T>) -> std::io::Result<T> {
        let started = Instant::now();
        let result = read();
        // into_json combines body IO and decoding; do not invent a finer phase.
        tracing::info!(
            target: "cas::cloud::request", phase = "body_complete",
            attempt_id = %self.id, elapsed_ms = millis(self.started.elapsed()),
            body_read_decode_ms = millis(started.elapsed()),
            outcome = if result.is_ok() { "ok" } else { "body_or_decode_error" },
            mutation_outcome = if self.mutation { "not_inferred" } else { "not_applicable" },
        );
        result
    }
}

fn millis(duration: Duration) -> u64 {
    duration.as_millis().min(u64::MAX as u128) as u64
}

fn bounded_response_id(value: Option<&str>) -> Option<&str> {
    value.filter(|id| {
        !id.is_empty()
            && id.len() <= 128
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_.:".contains(&byte))
    })
}

