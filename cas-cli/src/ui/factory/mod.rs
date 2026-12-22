//! The factory runtime from `cas_factory_runtime`, with the adapters that
//! install this application's hosts when the library loads.

pub use cas_factory_runtime::factory::*;

mod app_services;
mod daemon_hooks;
pub mod relay_token;

// @generated factory app tests (scripts/gen-factory-app-tests.py): begin
#[cfg(test)]
#[path = "app_tests/app.rs"]
pub mod app;
#[cfg(test)]
#[path = "app_tests/daemon.rs"]
pub mod daemon;
#[cfg(test)]
#[path = "app_tests/director.rs"]
pub mod director;
#[cfg(test)]
#[path = "app_tests/session.rs"]
pub mod session;
// @generated factory app tests: end
