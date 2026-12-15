use super::resume_brief_sender;

/// cas-d1e0: a caller with no agent record is not "unknown": the brief
/// names its factory session's supervisor, or at least the session.
#[test]
fn a_caller_without_a_record_sends_as_the_session_supervisor_cas_d1e0() {
    let mut lead = cas_types::Agent::new_with_role(
        "lead-id".into(),
        "swift-octopus-83".into(),
        cas_types::AgentRole::Supervisor,
    );
    lead.factory_session = Some("session-a".into());
    let live = vec![lead.clone()];

    assert_eq!(resume_brief_sender(Some(&lead), &live, Some("session-a")), "swift-octopus-83");
    assert_eq!(resume_brief_sender(None, &live, Some("session-a")), "swift-octopus-83");
    // cas-e13c: the exact fallbacks, so another session's supervisor
    // can never stand in for this one.
    assert_eq!(
        resume_brief_sender(None, &live, Some("session-b")),
        "supervisor (factory session session-b)"
    );
    assert_eq!(resume_brief_sender(None, &live, None), "supervisor");
}
