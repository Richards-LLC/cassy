//! The Hitchhiker's Guide project directory: one `projects.yaml` behind the CLI, MCP and Commander.

mod model;
mod registered;
mod registry;
pub mod scan;

pub use model::*;
pub use registered::registered_root;
pub use registry::{Guide, is_env_op_contract};
pub(crate) use registry::checkout_identity;
