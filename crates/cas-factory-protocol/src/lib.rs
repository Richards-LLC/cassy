#![cfg_attr(test, allow(clippy::disallowed_methods))]
//! Row, snapshot and style types for rendered Factory panes.
//!
//! Foundation (layer 1). No workspace dependencies are allowed.
//!
//! Run `cas factory worker-check --cas-root "$CAS_ROOT" -- nextest run -p cas-factory-protocol --lib -E 'test(=messages::tests::cases::test_cache_row_serde)'`.
//!
//! The live socket protocol is `cas-delivery`'s `factory_wire::protocol`, which
//! carries these rows to clients.

mod messages;

pub use messages::*;
