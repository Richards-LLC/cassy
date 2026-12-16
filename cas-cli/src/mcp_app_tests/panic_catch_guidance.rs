//! MCP tests from `crates/cas-mcp-server/src/tools/service/panic_catch.rs` that need the `cas` application.

use rmcp::model::{CallToolResult, ContentBlock, ErrorCode};

use crate::mcp::tools::service::panic_catch::dispatch_with_guidance;

#[tokio::test]
async fn recovery_guidance_dispatch_retains_panic_isolation() {
    let _env = crate::test_env_guard::TestEnvGuard::new();
    let dir = tempfile::TempDir::new().unwrap();
    let core = crate::mcp::CasCore::with_daemon(dir.path().to_path_buf(), None, None);
    let error = dispatch_with_guidance("task", core.clone(), async {
        panic!("guidance dispatch panic");
        #[allow(unreachable_code)]
        Ok(CallToolResult::success(vec![]))
    })
    .await
    .unwrap_err();
    assert_eq!(error.code, ErrorCode::INTERNAL_ERROR);

    let result = dispatch_with_guidance("task", core, async {
        Ok(CallToolResult::success(vec![ContentBlock::text(
            "literal mcp__cas__task stays",
        )]))
    })
    .await
    .unwrap();
    assert_eq!(
        result.content[0].as_text().unwrap().text,
        "literal mcp__cas__task stays"
    );
}
