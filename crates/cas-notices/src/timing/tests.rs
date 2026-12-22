use super::*;

#[test]
fn casb123_delivery_stalled_threshold_clamps_before_i64_store_boundary() {
    assert_eq!(
        delivery_stalled_threshold_i64(10_u64.pow(12)),
        10_i64.pow(12)
    );
    assert_eq!(
        delivery_stalled_threshold_i64(u64::MAX),
        i64::MAX,
        "oversized unsigned config must not wrap negative at the store boundary"
    );
}

/// cas-b5ad: whatever the configuration, a stalled message's sender is
/// told before the queue abandons the message, with time to act.
#[test]
fn stall_notice_always_precedes_abandonment_cas_b5ad() {
    let deadline = cas_store::PROMPT_RETRY_MAX_AGE_SECS;
    for configured in [30 * 60, 15 * 60, u64::MAX] {
        let threshold = delivery_stalled_threshold_before_abandonment(configured);
        assert!(threshold <= deadline - 3 * 60, "{configured} -> {threshold}");
    }
    assert_eq!(delivery_stalled_threshold_before_abandonment(10 * 60), 10 * 60);
    assert_eq!(delivery_stalled_threshold_before_abandonment(0), 0);
}
