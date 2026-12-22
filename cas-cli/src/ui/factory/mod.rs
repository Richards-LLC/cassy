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
#[path = "app_tests/boot.rs"]
pub mod boot;
#[cfg(test)]
#[path = "app_tests/buffer_backend.rs"]
pub mod buffer_backend;
#[cfg(test)]
#[path = "app_tests/cgroup.rs"]
pub mod cgroup;
#[cfg(test)]
#[path = "app_tests/client.rs"]
pub mod client;
#[cfg(test)]
#[path = "app_tests/daemon.rs"]
pub mod daemon;
#[cfg(test)]
#[path = "app_tests/director.rs"]
pub mod director;
#[cfg(test)]
#[path = "app_tests/input.rs"]
pub mod input;
#[cfg(test)]
#[path = "app_tests/layout.rs"]
pub mod layout;
#[cfg(test)]
#[path = "app_tests/model_catalog.rs"]
pub mod model_catalog;
#[cfg(test)]
#[path = "app_tests/notification.rs"]
pub mod notification;
#[cfg(test)]
#[path = "app_tests/orphan_gc.rs"]
pub mod orphan_gc;
#[cfg(test)]
#[path = "app_tests/process_groups.rs"]
pub mod process_groups;
#[cfg(test)]
#[path = "app_tests/renderer.rs"]
pub mod renderer;
#[cfg(test)]
#[path = "app_tests/server_registry.rs"]
pub mod server_registry;
#[cfg(test)]
#[path = "app_tests/session.rs"]
pub mod session;
#[cfg(test)]
#[path = "app_tests/sessions.rs"]
pub mod sessions;
#[cfg(test)]
#[path = "app_tests/status_bar.rs"]
pub mod status_bar;
// @generated factory app tests: end
