//! Shared test fixtures for CAS e2e tests
//!
//! Provides reusable test infrastructure.

#[cfg(target_os = "macos")]
mod cas_instance;
mod mock_server;

pub use mock_server::CloudMockServer;

#[cfg(target_os = "macos")]
pub use cas_instance::new_cas_instance;
