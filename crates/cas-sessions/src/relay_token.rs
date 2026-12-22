//! Reading a session's Commander relay token, and the hub's handshake with it.

use std::path::{Path, PathBuf};

/// WebSocket handshake header the hub relay presents to a session daemon.
pub const RELAY_TOKEN_HEADER: &str = "x-cas-relay-token";

pub fn token_path(hub_root: &Path, session: &str) -> PathBuf {
    hub_root
        .join("relay-tokens")
        .join(format!("{session}.token"))
}

pub fn read(hub_root: &Path, session: &str) -> Option<String> {
    std::fs::read_to_string(token_path(hub_root, session))
        .ok()
        .map(|token| token.trim().to_owned())
        .filter(|token| !token.is_empty())
}

pub type HandshakeRequest = tokio_tungstenite::tungstenite::handshake::client::Request;

/// The hub's upstream request to a session daemon, carrying the relay token.
pub fn upstream_request(port: u16, token: Option<&str>) -> anyhow::Result<HandshakeRequest> {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let mut request = format!("ws://127.0.0.1:{port}").into_client_request()?;
    if let Some(token) = token {
        request
            .headers_mut()
            .insert(RELAY_TOKEN_HEADER, token.parse()?);
    }
    Ok(request)
}
