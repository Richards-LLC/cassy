//! Terminal UI - Factory mode with shared components. The runtime lives in
//! `cas_factory_runtime`; the adapters that bind it to this application stay
//! here, so `cas::ui::*` paths are unchanged.

pub use cas_factory_runtime::{components, markdown, theme, widgets, word_wrap};
pub mod factory;
pub(crate) mod message_delivery;
mod server_ops_adapter;
pub(crate) use server_ops_adapter::install_server_ops_host;
