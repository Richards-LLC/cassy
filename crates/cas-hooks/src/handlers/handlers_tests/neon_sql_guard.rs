//! cas-d8fc (GH #907): a factory worker's Neon SQL write is refused unless
//! branchId names a non-production branch; reads are unaffected.
use crate::handlers::handle_pre_tool_use;
use cas_core::hooks::types::{HookInput, HookOutput};

