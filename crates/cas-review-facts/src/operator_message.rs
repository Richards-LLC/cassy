//! The operator's own Commander message, by its queue id.

/// The queued message `id` when it is the operator's own: a verified stamp from
/// the paired device that sent it, through Commander.
pub fn operator_message(root: &std::path::Path, id: i64) -> Result<Option<cas_store::QueuedPrompt>, crate::error::CasError> {
    Ok(crate::store::open_prompt_queue_store(root)?.queued_prompt(id)?.filter(|row| {
        row.source.starts_with("commander:")
            && row.operator.as_ref().is_some_and(|stamp| stamp.verified && !stamp.device_id.is_empty()
                && row.origin.as_ref().and_then(cas_store::QueueOrigin::verified_device_id) == Some(stamp.device_id.as_str()))
    }))
}
