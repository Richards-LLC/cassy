use cas_types::VerificationDispatch;
use rusqlite::Connection;

use crate::Result;
use crate::verification_store::{
    get_verification_dispatch_with_conn, invalidate_drifted_dispatch,
    retry_verification_dispatch_after_error_with_conn,
};

/// A review stopped at owed evidence ends its attempt. The ERROR stays on
/// record, and the next close mints a fresh dispatch at the same tip.
pub fn end_held_verification_dispatch_with_conn(
    conn: &Connection, dispatch_id: &str, verifier_agent_id: &str,
    capability_id: Option<&str>, supervisor_direct: bool,
) -> Result<VerificationDispatch> {
    retry_verification_dispatch_after_error_with_conn(conn, dispatch_id, verifier_agent_id, capability_id, supervisor_direct)?;
    invalidate_drifted_dispatch(conn, &get_verification_dispatch_with_conn(conn, dispatch_id)?)
}
