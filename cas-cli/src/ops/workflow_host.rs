//! The application services `cas_workflow` calls back into: MCP handlers,
//! hooks, the factory UI and the CLI.
//!
//! The host installs itself when this library loads, before `main` and
//! before any test thread, so no caller sees the workflow without it. Each
//! workflow module's hooks are implemented for [`Host`] next to the services
//! they call.

/// This application, as the workflow modules' host.
pub(crate) struct Host;

static HOST: Host = Host;

/// Install this application as the workflow modules' host. Loading the
/// library already did; `main` repeats it so the binary never depends on
/// the loader alone.
pub fn install_workflow_host() {
    static GATES: cas_workflow::start_advice::StaffingGates = cas_workflow::start_advice::StaffingGates {
        list_ready_tasks: cas_delivery::ready_tasks::list_ready_tasks,
        delivery_wait: cas_delivery::ready_tasks::delivery_wait,
        ensure_staffing_allowed: cas_delivery::epic_design_review::ensure_staffing_allowed,
        repair_refusal: |store, id| crate::mcp::tools::core::task::repair_class::require_class(store, id, None).err(),
    };
    cas_workflow::host::install(&HOST, &GATES);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod load_time_install {
    // The loader calls this before `main` and before the test harness starts
    // any test thread.
    #[used]
    #[cfg_attr(target_os = "linux", unsafe(link_section = ".init_array"))]
    #[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__mod_init_func"))]
    static INIT: extern "C" fn() = install;

    extern "C" fn install() {
        super::install_workflow_host();
    }
}

impl cas_workflow::host::WorkflowHost for Host {
    fn supervisor_context<'a>(
        &self,
        core: &'a dyn std::any::Any,
    ) -> Option<(&'a std::path::Path, String)> {
        let core = core.downcast_ref::<crate::mcp::CasCore>()?;
        let supervisor = core.resolve_live_supervisor_authority().ok()?;
        Some((&core.cas_root, supervisor.id))
    }
}
