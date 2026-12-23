//! Fixtures shared by `mcp_tests::preassigned_start_message_order` and `cas-cli/src/mcp_app_tests/preassigned_start_message_order.rs`.

use crate::store::AgentStore;
use crate::types::{Agent, AgentRole, AgentType};

pub fn register_agent(
    store: &dyn AgentStore,
    id: &str,
    name: &str,
    role: AgentRole,
    factory_session: &str,
) {
    let mut agent = Agent::new(id.to_string(), name.to_string());
    agent.role = role;
    agent.agent_type = match role {
        AgentRole::Worker => AgentType::Worker,
        _ => AgentType::Primary,
    };
    agent.factory_session = Some(factory_session.to_string());
    store.register(&agent).expect("register agent");
}
