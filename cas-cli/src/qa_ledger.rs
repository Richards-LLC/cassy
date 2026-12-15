//! The QA ledger grammar from `cas_factory_ops`, plus the application hooks
//! its tests drive.

pub use cas_factory_ops::qa_ledger::*;

#[cfg(test)]
pub trait QaTestHooks {
    fn run_cli<'a>(&self, args: impl IntoIterator<Item = &'a str>) -> anyhow::Result<()>;
    fn pre_tool_use(
        &self,
        root: &std::path::Path,
        input: &cas_core::hooks::types::HookInput,
    ) -> serde_json::Value;
    fn evidence_notes(
        &self,
        root: &std::path::Path,
        task: &cas_types::Task,
        repo: &std::path::Path,
        head: &str,
        paths: &[String],
    ) -> Result<Vec<String>, String>;
}
