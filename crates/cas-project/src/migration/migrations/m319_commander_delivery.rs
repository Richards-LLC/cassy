use crate::migration::{Migration, Subsystem};

pub const MIGRATION: Migration = Migration {
    id: 319,
    name: "commander_delivery",
    subsystem: Subsystem::Tasks,
    description: "Identify Commander databases and retain ordered encrypted delivery parts",
    up: cas_store::COMMANDER_DELIVERY_SCHEMA,
    detect: Some("SELECT
        EXISTS (SELECT 1 FROM sqlite_master WHERE type='table' AND name='commander_database')
        AND EXISTS (SELECT 1 FROM sqlite_master WHERE type='table' AND name='operator_cloud_parts')
        AND EXISTS (SELECT 1 FROM sqlite_master WHERE type='index' AND name='idx_operator_cloud_parts_turn')
        AND EXISTS (SELECT 1 FROM sqlite_master WHERE type='trigger' AND name='operator_parts_follow_local_purge')"),
};
