//! The factory runtime from `cas_factory_runtime`, with the adapters that
//! install this application's hosts when the library loads.

pub use cas_factory_runtime::factory::*;

mod app_services;
mod daemon_hooks;
pub mod relay_token;
