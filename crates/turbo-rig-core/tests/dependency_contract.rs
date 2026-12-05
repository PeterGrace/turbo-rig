use rig_agent::agent::AgentBuilder;
use rig_core::{
    catalog::Catalog,
    message::ToolName,
    providers::registry::{ConnectOptions, ProviderId},
    tool::{DynamicTool, ToolOutput},
};
use rig_rmcp::{McpConnection, McpTool};
use rmcp::transport::auth::{
    AuthorizationManager, AuthorizationRequest, AuthorizationSession, CredentialStore,
    InMemoryCredentialStore, InMemoryStateStore, StateStore,
};
use serde_json::json;

#[test]
fn published_rig_constructs_dynamic_tool_and_selected_model()
-> Result<(), Box<dyn std::error::Error>> {
    let tool = DynamicTool::new(
        ToolName::new("fixture")?,
        "fixture tool",
        json!({}),
        |args| Box::pin(async move { Ok(ToolOutput::json(args)) }),
    );
    let selection = ProviderId::resolve("openai")?;
    let config = selection
        .config("fixture-key")
        .expect("registered provider");
    assert_eq!(config.id(), Some(selection));
    let model = Catalog::builtin().connect_with(
        "openai/fixture-model",
        ConnectOptions::new().api_key("fixture-key"),
    )?;
    let _agent = AgentBuilder::new(model).dynamic_tool(tool).build();
    Ok(())
}

#[test]
fn published_rmcp_auth_and_bridge_types_unify() {
    fn stores(_: &dyn CredentialStore, _: &dyn StateStore) {}
    stores(&InMemoryCredentialStore::new(), &InMemoryStateStore::new());
    let _request = AuthorizationRequest::new("http://127.0.0.1:12345/callback")
        .with_preregistered_client("fixture-client");
    let _session_new = AuthorizationSession::new;
    let _callback = AuthorizationSession::handle_callback_url;
    let _manager_new = AuthorizationManager::new::<&str>;
    let _convert: fn(McpTool) -> Result<DynamicTool, _> = DynamicTool::try_from;
    let _list = McpConnection::list_tools;
    let _: Option<rig_rmcp::rmcp::model::ClientConfig> = Some(rmcp::model::ClientConfig::default());
}
