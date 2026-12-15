//! Coordination from `cas_factory_ops`, plus the halves that drive the
//! factory UI daemon and Violet: runtime inventory and source reactions.

pub use cas_factory_ops::coordination::{binding_intake, binding_reconciliation, external_work};
#[cfg(feature = "mcp-proxy")]
pub use cas_factory_ops::coordination::stakeholder_contacts;

mod binding_runtime;
pub(crate) mod source_reactions;

pub mod binding_repair {
    pub(crate) use super::binding_runtime::RuntimeSnapshot;
    pub use cas_factory_ops::coordination::binding_repair::*;

    #[cfg(test)]
    use super::binding_runtime::RuntimeInventory;
    #[cfg(test)]
    use super::{
        binding_intake::{IntakeJournal, IntakeScope},
        binding_reconciliation::ReconciliationCode,
    };
    #[cfg(test)]
    use std::{path::Path, time::Duration};
    #[cfg(test)]
    use uuid::Uuid;

    #[cfg(test)]
    mod tests;
}
