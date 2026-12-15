use crate::hooks::types::HookOutput;

/// The guard codes a pre-tool answer warned about while the call proceeded.
pub(super) fn pretool_warned(output: &HookOutput) -> Vec<&'static str> {
    serde_json::to_value(output)
        .unwrap()
        .pointer("/hookSpecificOutput/additionalContext")
        .and_then(|context| context.as_str())
        .map(crate::gates::codes_in)
        .unwrap_or_default()
}

/// Whether a pre-tool answer blocks the call.
pub(super) fn pretool_blocked(output: &HookOutput) -> bool {
    serde_json::to_value(output)
        .unwrap()
        .pointer("/hookSpecificOutput/permissionDecision")
        .and_then(|decision| decision.as_str())
        == Some("deny")
}
