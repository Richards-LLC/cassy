//! MCP tests from `crates/cas-mcp-server/src/tools/core/memory.rs` that need the `cas` application.

use rmcp::handler::server::wrapper::Parameters;

use crate::mcp::tools::core::memory::secret_refusal_fixtures::{fixture, remember};

#[tokio::test]
async fn remember_keeps_an_ordinary_memory_with_a_redaction_placeholder_cas_7c32() {
    let (_env, _temp, core) = fixture();
    core.cas_remember(Parameters(remember(
        "Authorization: REDACTED\nCookie: [REDACTED]\nthe keys live in the secret store",
        None,
    )))
    .await
    .expect("a redaction placeholder is not a secret");
    assert_eq!(core.open_store().unwrap().list().unwrap().len(), 1);
}
