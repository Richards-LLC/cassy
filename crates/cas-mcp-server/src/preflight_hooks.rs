//! Bind factory checks to the same repository and delivery evidence as MCP.
mod repository_probe;

#[cfg(test)]
mod factory_preflight_tests;

/// cas-ec74 — the producer half of cas-0147, proved end to end.
///
/// cas-0147 fixed the CONSUMER (the prompt revalidation gate) so a
/// microsecond of clock drift no longer destroyed a notification. cas-ec74
/// fixes the PRODUCER so the drift does not exist in the first place: the
/// store returns the stamp it persisted, and the occurrence is derived from
/// that return value instead of from a second `Utc::now()`.
///
/// These tests drive a real `SqliteTaskStore` rather than fabricated
/// timestamps, so they fail if either half regresses — a store that stops
/// returning its persisted stamp, or a gate that goes back to exact equality.
#[cfg(test)]
mod cas_ec74_producer_round_trip_tests;
