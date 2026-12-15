use std::time::Duration;

use serde_json::Value;

use super::{CloudCoordinationPort, RemoteError};

#[derive(Clone)]
pub struct HttpCloudCoordinationPort {
    endpoint: String,
    token: String,
}

impl HttpCloudCoordinationPort {
    pub fn new(endpoint: impl Into<String>, token: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into().trim_end_matches('/').to_string(),
            token: token.into(),
        }
    }

    fn decode_response(response: ureq::Response) -> Result<Value, RemoteError> {
        response
            .into_json()
            .map_err(|error| RemoteError::unavailable(format!("invalid Cloud response: {error}")))
    }
}

impl CloudCoordinationPort for HttpCloudCoordinationPort {
    fn post(&self, path: &str, payload: &Value, timeout: Duration) -> Result<Value, RemoteError> {
        let url = format!("{}{}", self.endpoint, path);
        let response = crate::cloud::mutation_request("POST", &url)
            .timeout(timeout)
            .set("Authorization", &format!("Bearer {}", self.token))
            .set("Content-Type", "application/json")
            .send_json(payload);
        match response {
            Ok(response) | Err(ureq::Error::Status(_, response)) => Self::decode_response(response),
            Err(ureq::Error::Transport(error)) => {
                let message = error.to_string();
                let timed_out = message.to_ascii_lowercase().contains("timed out");
                Err(RemoteError { message, timed_out, reconnecting: false })
            }
        }
    }

    fn lookup(
        &self,
        request_id: &str,
        registration_id: &str,
        timeout: Duration,
    ) -> Result<Value, RemoteError> {
        self.get(
            &format!("/api/coordination/operations/{request_id}"),
            &[("registration_id", registration_id)],
            timeout,
        )
    }

    fn get(&self, path: &str, query: &[(&str, &str)], timeout: Duration) -> Result<Value, RemoteError> {
        let mut request = ureq::get(&format!("{}{}", self.endpoint, path))
            .timeout(timeout)
            .set("Authorization", &format!("Bearer {}", self.token));
        for (name, value) in query {
            request = request.query(name, value);
        }
        match request.call() {
            Ok(response) | Err(ureq::Error::Status(_, response)) => Self::decode_response(response),
            Err(ureq::Error::Transport(error)) => {
                let message = error.to_string();
                let timed_out = message.to_ascii_lowercase().contains("timed out");
                Err(RemoteError { message, timed_out, reconnecting: false })
            }
        }
    }
}
