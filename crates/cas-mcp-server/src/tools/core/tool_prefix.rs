//! The tool prefix a Cassy-authored instruction starts with, for the current caller.

tokio::task_local! {
    pub(crate) static CALLER_PREFIX: (&'static str, Option<&'static str>);
}

/// Free lifecycle gates use the service caller captured inside panic dispatch.
/// Direct core/CLI callers retain the existing process-own harness fallback.
pub fn caller_prefix() -> &'static str {
    CALLER_PREFIX
        .try_with(|prefix| prefix.0)
        .unwrap_or_else(|_| crate::harness_policy::own_tool_prefix())
}

/// Delegated supervisor commands use registered recipient evidence in MCP
/// requests. Direct legacy gate callers retain the explicit supervisor policy.
pub fn supervisor_prefix() -> &'static str {
    CALLER_PREFIX
        .try_with(|prefix| prefix.1.unwrap_or(""))
        .unwrap_or_else(|_| {
            crate::harness_policy::supervisor_harness_from_env()
                .backend()
                .capabilities()
                .tool_prefix
        })
}
