use super::*;
use crate::hub::{HubRuntimePaths, MachineIdentityStore};

#[test]
fn missing_runtime_receipt_does_not_create_identity_sessions_or_enrollment() {
    let home = tempfile::tempdir().unwrap();
    let paths = HubRuntimePaths::for_home(home.path());
    let receipt = collect_runtime_receipt(
        &paths,
        None,
        Observation::new(
            ObservationState::Unknown,
            "runtime_record_unavailable",
            "test",
        ),
        Observation::new(
            ObservationState::Unknown,
            "no_owned_publication_observed",
            "test",
        ),
        chrono::Utc::now(),
    );
    assert!(!home.path().join(".cas").exists());
    assert!(receipt.hub_id.is_none());
    assert!(receipt.current_os_boot_id.is_none());
    assert!(receipt.recorded_hub_instance_id.is_none());
    assert_eq!(receipt.factory.health.reason, "no_registered_factories");
    assert_eq!(
        receipt.independent_monitoring.state,
        ObservationState::Unknown
    );
    assert!(!receipt.boot_prerequisites.reboot_verified);
}

#[test]
fn healthy_hub_receipt_never_promises_public_reachability_or_rebooted_jobs() {
    let home = crate::test_paths::private_hub_tempdir();
    let paths = HubRuntimePaths::for_home(home.path());
    let identity = MachineIdentityStore::new(paths.root())
        .load_or_create()
        .unwrap();
    std::fs::write(
        home.path().join(".cas/config.toml"),
        "[cloud]\ntoken = 'receipt-must-not-export-this'\n",
    )
    .unwrap();
    let receipt = collect_runtime_receipt(
        &paths,
        None,
        Observation::new(
            ObservationState::Healthy,
            "loopback_health_and_lock_ready",
            "test",
        ),
        Observation::new(
            ObservationState::Failed,
            "serve_publication_unavailable",
            "test",
        ),
        chrono::Utc::now(),
    );
    assert_eq!(receipt.hub_id.as_deref(), Some(identity.id.as_str()));
    assert_eq!(receipt.hub.state, ObservationState::Healthy);
    assert_eq!(receipt.serve_publication.state, ObservationState::Failed);
    assert_eq!(
        receipt.external_reachability.state,
        ObservationState::Unknown
    );
    assert_eq!(receipt.factory.jobs_resumed, None);
    assert_eq!(receipt.factory.health.state, ObservationState::Unknown);
    let output = serde_json::to_string(&receipt).unwrap();
    assert!(!output.contains("receipt-must-not-export-this"));
    assert!(!output.contains(home.path().to_str().unwrap()));
    assert!(!home.path().join(".cas/sessions").exists());
    assert!(
        chrono::DateTime::parse_from_rfc3339(&receipt.observed_at).unwrap()
            >= chrono::DateTime::parse_from_rfc3339(&receipt.probe_window_started_at).unwrap()
    );
}
