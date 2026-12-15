//! Terminal UI - Factory mode with shared components

pub mod components;
pub mod factory;
pub mod markdown;
pub(crate) mod message_delivery;
mod server_ops_adapter;
pub(crate) use server_ops_adapter::install_server_ops_host;
pub mod theme;
pub mod widgets;
pub(crate) mod word_wrap;
