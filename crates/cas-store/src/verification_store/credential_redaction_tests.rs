use super::*;

#[test]
fn the_issued_capability_debug_never_prints_the_bearer() {
    let issued = IssuedVerifierCapability {
        capability: cas_types::VerifierCapability {
            id: "cap-1".to_string(),
            task_id: "cas-c75d".to_string(),
            dispatch_id: None,
            issuer_agent_id: "sup-1".to_string(),
            verifier_agent_id: None,
            token_hash: "hash-only".to_string(),
            issued_at: chrono::Utc::now(),
            expires_at: chrono::Utc::now(),
            bound_at: None,
            consumed_at: None,
        },
        token: "SECRET-tok-9f3a1c".to_string(),
    };
    let rendered = format!("{issued:?}");
    assert!(
        !rendered.contains("SECRET-tok-9f3a1c"),
        "the bearer exists only on its way to the verifier child: {rendered}"
    );
    assert!(rendered.contains("[redacted]"), "{rendered}");
    assert!(
        rendered.contains("cap-1") && rendered.contains("hash-only"),
        "the capability and its token HASH stay visible; only the bearer goes: {rendered}"
    );
}
