//! The Hitchhiker's Guide project directory: one `projects.yaml` behind the CLI, MCP and Commander.

mod env_op;
mod hitchhiker;
mod model;
mod op_token;
mod registered;
mod registry;
pub mod scan;
mod secret_item;

pub use env_op::{EnvCheck, EnvOp, EnvRefusal};
pub use hitchhiker::{Caller, RunRefusal, hitchhiker, service_account};
pub use model::*;
pub use op_token::{TokenError, TokenStore};
pub use registered::registered_root;
pub use registry::{Guide, is_env_op_contract};
pub use secret_item::{SecretAction, SecretTarget, secret_item};
pub(crate) use registry::checkout_identity;
pub use registry::onboarding::{Infra, InfraService, OnboardMode, OnboardStatus, Onboarding, VaultStatus};
