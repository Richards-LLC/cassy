use super::*;

#[test]
fn h1_origin_01_pre_auth_exposes_health_only_and_rejects_mutations() {
    let auth = PreAuthAuthorizer;

    assert!(auth.authorize(&HubRequest::health()).is_allowed());
    assert!(auth.authorize(&HubRequest::sessions(None)).is_denied());
    assert!(
        auth.authorize(&HubRequest::sessions(Some("https://evil.example")))
            .is_denied()
    );
    assert!(
        auth.authorize(&HubRequest::mutation(Some("http://127.0.0.1:4173")))
            .is_denied()
    );

    let health = HealthResponse::ready();
    let json = serde_json::to_value(health).unwrap();
    assert_eq!(json["schema_version"], 1);
    assert_eq!(json["ready"], true);
    assert_eq!(json["build"], cas_types::CAS_VERSION);
    assert_eq!(json.as_object().unwrap().len(), 3);
}

#[test]
fn h1_tls_02_plaintext_control_is_loopback_only() {
    let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 4173);
    let lan = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 10, 22)), 4173);

    assert!(validate_control_bind(loopback, TransportSecurity::Plaintext).is_ok());
    assert!(validate_control_bind(lan, TransportSecurity::Plaintext).is_err());
    assert!(validate_control_bind(lan, TransportSecurity::Tls13).is_ok());
    assert!(
        validate_control_bind(lan, TransportSecurity::TrustedLoopbackTlsProxy).is_err(),
        "a loopback TLS proxy never authorizes a non-loopback hub listener"
    );
}

#[test]
fn h1_machine_identity_is_stable_on_disk() {
    let temp = private_tempdir();
    let state_dir = temp.path().join("hub");
    let store = MachineIdentityStore::new(&state_dir);

    let first = store.load_or_create().unwrap();
    let second = store.load_or_create().unwrap();

    assert_eq!(first, second);
    assert!(!first.id.is_empty());
    assert_eq!(
        std::fs::read_to_string(state_dir.join("machine-id")).unwrap(),
        first.id
    );
}

#[test]
fn h1_runtime_state_is_single_instance_and_round_trips() {
    let temp = private_tempdir();
    let paths = HubRuntimePaths::new(temp.path().join("hub"));
    let first_lock = paths.acquire_instance_lock().unwrap();
    assert!(paths.acquire_instance_lock().is_err());
    let owner = paths.read_lock_owner().unwrap();
    assert_eq!(owner.pid, std::process::id());
    assert_eq!(owner.phase, "starting");

    let record = HubProcessRecord {
        pid: std::process::id(),
        sid: None,
        pgid: None,
        bind: "127.0.0.1".into(),
        port: 4173,
        version: cas_types::CAS_VERSION.into(),
        started_at: "2026-08-09T00:00:00Z".into(),
        cgroup: None,
        launched_by: None,
        launched_at: None,
        public_url: None,
        tailscale_serve_port: None,
        tailscale_cli: None,
        tailscale_serve_target: None,
        transport_warning: None,
        nofile_limit: None,
        kernel_assigned_port: false,
    };
    paths.write_process_record(&record).unwrap();
    assert_eq!(paths.read_process_record().unwrap(), record);

    drop(first_lock);
    assert!(paths.read_lock_owner().is_none());
    assert!(paths.acquire_instance_lock().is_ok());
}

/// cas-b01a: the restart runs the installed binary's own lifecycle command at
/// the address the hub already serves.
#[test]
fn hub_restart_command_runs_the_installed_binary_at_the_recorded_address() {
    let command = crate::hub::hub_restart_command(std::path::Path::new("/opt/cas/bin/cas"), "127.0.0.1", 4317);
    assert_eq!(command.get_program(), "/opt/cas/bin/cas");
    assert_eq!(
        command.get_args().collect::<Vec<_>>(),
        ["hub", "restart", "--bind", "127.0.0.1", "--port", "4317"]
    );
}
