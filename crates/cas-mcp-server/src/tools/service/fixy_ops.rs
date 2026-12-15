use anyhow::Context;
use rmcp::ErrorData as McpError;
use rmcp::model::{CallToolResult, ErrorCode};
use serde_json::{Value, json};

use super::CasService;
use crate::config::Config;
use crate::fixy::{self, FixyError};
use crate::mcp::server::CasCore;
use crate::mcp::tools::FixyRequest;

pub(super) enum Operation {
    Create,
    Edit,
}

impl CasService {
    pub(super) async fn fixy_dispatch(
        &self,
        operation: Operation,
        req: FixyRequest,
    ) -> Result<CallToolResult, McpError> {
        let core = self.inner.clone();
        let outcome = tokio::task::spawn_blocking(move || apply(&core, operation, req))
            .await
            .map_err(|err| Self::error(ErrorCode::INTERNAL_ERROR, err.to_string()))?;
        Ok(match outcome {
            Ok(value) => CallToolResult::structured(value),
            Err(err) if matches!(err.downcast_ref::<FixyError>(), Some(FixyError::Conflict)) => {
                CallToolResult::structured_error(
                    json!({"code": "fixy_conflict", "message": format!("{err:#}")}),
                )
            }
            Err(err) => CasCore::tool_error(format!("{err:#}")),
        })
    }
}

fn apply(core: &CasCore, operation: Operation, req: FixyRequest) -> anyhow::Result<Value> {
    let cas_dir = &core.cas_root;
    let config = Config::load(cas_dir)?;
    let client = fixy::client(cas_dir, &config)?;
    let store = core
        .open_task_store()
        .map_err(|err| anyhow::anyhow!("{}", err.message))?;
    let mut fields = req.fields;
    match operation {
        Operation::Create => {
            let workspace =
                fixy::create_item_workspace(&client, &config, cas_dir, req.workspace, &mut fields)?;
            let created = fixy::create_item(
                &client,
                &*store,
                cas_dir,
                &workspace,
                req.task_id.as_deref(),
                fields,
            )?;
            Ok(json!({
                "external_ref": created.item.link(),
                "item": created.value,
                "found": created.found,
            }))
        }
        Operation::Edit => {
            let reference = req
                .item
                .as_deref()
                .filter(|item| !item.trim().is_empty())
                .context("fixy edit requires an item reference")?;
            anyhow::ensure!(!fields.is_empty(), "fixy edit requires fields to update");
            let item = fixy::resolve(
                || Ok(store),
                reference,
                || fixy::item_workspace(&client, &config, cas_dir),
            )?;
            let value = fixy::edit_item(&client, cas_dir, &item, fields)?;
            Ok(json!({"external_ref": item.link(), "item": value}))
        }
    }
}
