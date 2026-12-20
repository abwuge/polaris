mod config;
mod coords;
mod platform;
mod safety;
mod tools;

use std::sync::Arc;

use anyhow::{bail, Result};
use polaris_plugin_sdk::plugin_io::{self, PluginConfiguration};
use serde_json::{json, Value};

use crate::config::ComputerUseConfig;
use crate::platform::{default_backend, DesktopBackend};
use crate::tools::{parse_tool_invoke_request, ToolService};

pub const PLUGIN_ID: &str = "computer-use";

pub async fn handle_rpc<B: DesktopBackend + ?Sized>(
    service: &ToolService<B>,
    method: &str,
    data: Value,
) -> Result<Value> {
    match method {
        "describe" => Ok(json!([plugin_io::VERSION, PLUGIN_ID])),
        "configure" => {
            let payload: PluginConfiguration = serde_json::from_value(data)?;
            let next = ComputerUseConfig::parse(&payload.settings)?;
            service.update_config(next).await;
            Ok(json!(null))
        }
        "list_tools" => Ok(serde_json::to_value(service.list_tools())?),
        "invoke_tool" => {
            let request = parse_tool_invoke_request(data)?;
            let response = service.invoke_tool(request).await;
            Ok(serde_json::to_value(response)?)
        }
        "reset_emergency_stop" => {
            service.reset_emergency_stop();
            Ok(json!({ "reset": true }))
        }
        other => bail!("Unsupported computer-use RPC method '{other}'"),
    }
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> Result<()> {
    let backend = default_backend();
    let service = Arc::new(ToolService::new(backend, ComputerUseConfig::default()));

    plugin_io::serve(move |method, data| {
        let service = Arc::clone(&service);
        async move { handle_rpc(service.as_ref(), &method, data).await }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use polaris_plugin_sdk::tool::{ToolInvokeRequest, ToolInvokeResponse, ToolSpec};

    use crate::config::MANIFEST_JSON;
    use crate::tools::tests::MockBackend;

    #[tokio::test]
    async fn end_to_end_rpc_dispatch_covers_describe_configure_list_invoke_and_reset() {
        let backend = MockBackend::with_frontmost("Safari", "com.apple.Safari");
        let service = ToolService::new(backend.clone(), ComputerUseConfig::default());

        // 1. describe
        let desc = handle_rpc(&service, "describe", json!({})).await.unwrap();
        assert_eq!(desc, json!([plugin_io::VERSION, "computer-use"]));

        // 2. list_tools
        let listed = handle_rpc(&service, "list_tools", json!({})).await.unwrap();
        let specs: Vec<ToolSpec> = serde_json::from_value(listed).unwrap();
        assert_eq!(specs.len(), 8);

        // 3. configure (switch to readonly -> blocks click)
        let mut settings = PluginConfiguration::defaults(MANIFEST_JSON).unwrap();
        settings.insert("safety-mode".into(), "readonly".into());
        let cfg_payload = serde_json::to_value(PluginConfiguration {
            settings: settings.clone(),
            transport: None,
        })
        .unwrap();
        let cfg_res = handle_rpc(&service, "configure", cfg_payload).await.unwrap();
        assert_eq!(cfg_res, json!(null));

        let click_req = ToolInvokeRequest {
            tool: "mouse".into(),
            arguments: json!({"action": "left_click", "x": 500, "y": 500}),
            intent: "click center".into(),
            task_id: Some("task-1".into()),
            workspace: None,
            confirmed: false,
        };
        let denied_val = handle_rpc(
            &service,
            "invoke_tool",
            serde_json::to_value(&click_req).unwrap(),
        )
        .await
        .unwrap();
        let denied: ToolInvokeResponse = serde_json::from_value(denied_val).unwrap();
        assert!(denied.is_error);
        assert!(denied.output.contains("readonly"));

        // 4. configure back to tiered, trigger emergency stop, verify block & reset_emergency_stop
        settings.insert("safety-mode".into(), "tiered".into());
        let tiered_payload = serde_json::to_value(PluginConfiguration {
            settings,
            transport: None,
        })
        .unwrap();
        handle_rpc(&service, "configure", tiered_payload)
            .await
            .unwrap();

        service.emergency_stop_flag().trigger();
        let stopped_val = handle_rpc(
            &service,
            "invoke_tool",
            serde_json::to_value(&click_req).unwrap(),
        )
        .await
        .unwrap();
        let stopped: ToolInvokeResponse = serde_json::from_value(stopped_val).unwrap();
        assert!(stopped.is_error);
        assert!(stopped.emergency_stopped);

        let reset_val = handle_rpc(&service, "reset_emergency_stop", json!({}))
            .await
            .unwrap();
        assert_eq!(reset_val, json!({"reset": true}));

        let ok_val = handle_rpc(
            &service,
            "invoke_tool",
            serde_json::to_value(&click_req).unwrap(),
        )
        .await
        .unwrap();
        let ok: ToolInvokeResponse = serde_json::from_value(ok_val).unwrap();
        assert!(!ok.is_error);
        assert!(!ok.emergency_stopped);
        assert_eq!(ok.images.len(), 1);

        // 5. unknown method returns error
        assert!(handle_rpc(&service, "unknown_method", json!({}))
            .await
            .is_err());
    }
}
