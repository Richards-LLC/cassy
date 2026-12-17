use crate::migration::{Migration, Subsystem};

pub const MIGRATION: Migration = Migration {
    id: 315,
    name: "verification_dispatch_owner_binding",
    subsystem: Subsystem::Verification,
    description: "Record the owner's factory session and machine on a verification dispatch (cas-89f0)",
    up: &[
        cas_store::VERIFICATION_DISPATCH_OWNER_FACTORY_SESSION_STATEMENT,
        cas_store::VERIFICATION_DISPATCH_OWNER_MACHINE_STATEMENT,
    ],
    detect: Some(
        "SELECT (SELECT COUNT(*) FROM pragma_table_info('verification_dispatches')
                 WHERE name IN ('owner_factory_session', 'owner_machine_id')) = 2",
    ),
};
