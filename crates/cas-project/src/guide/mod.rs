//! The Hitchhiker's Guide project directory: one `projects.yaml` behind the CLI, MCP and Commander.

mod model;
mod registered;
mod registry;
pub mod scan;

pub use model::*;
pub use registered::registered_root;
pub use registry::Guide;
pub(crate) use registry::checkout_identity;
pub use registry::onboarding::{Infra, InfraService, OnboardMode, OnboardStatus, Onboarding, VaultStatus};
