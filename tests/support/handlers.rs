use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, ensure};
use reqwest::Method;
use serde_json::{Value, json};

use super::{CORE, Harness};

const HANDLERS: &str = "/api/v1/tool-handlers";
const BINDING: &str = "/api/v1/tool-handlers/default/facade";

impl Harness {
    pub async fn verify_handler_lifecycle(&self) -> Result<()> {
        Box::pin(self.exercise_handler_replacements()).await?;

        let second = self.start_core("handler-restart.log").await?;
        self.verify_handler_result("replacement").await?;
        self.successful_request(Method::DELETE, BINDING, None)
            .await?;
        ensure!(!self.http.tools(&self.mcp_url()).await?.contains("facade"));
        second.stop().await?;

        let third = self.start_core("handler-removed.log").await?;
        ensure!(!self.http.tools(&self.mcp_url()).await?.contains("facade"));
        third.stop().await
    }

    async fn exercise_handler_replacements(&self) -> Result<()> {
        let first = self.start_core("handler-first.log").await?;
        self.install_result_handler("initial").await?;
        self.verify_handler_result("initial").await?;
        self.verify_failed_handler_replacement().await?;
        self.verify_handler_result("initial").await?;
        self.verify_handler_fuel_limit().await?;
        self.install_result_handler("replacement").await?;
        self.verify_handler_result("replacement").await?;
        first.stop().await
    }

    async fn verify_failed_handler_replacement(&self) -> Result<()> {
        let missing = self.evidence.join("missing.wat");
        let reply = self
            .http
            .request(
                Method::PUT,
                &self.management_url(HANDLERS),
                Some(&json!([handler_definition(&missing)])),
            )
            .await?;
        ensure!(
            reply.status == 400,
            "invalid replacement accepted: {}",
            reply.body
        );
        Ok(())
    }

    async fn verify_handler_fuel_limit(&self) -> Result<()> {
        let mut definition = handler_definition(&self.result_handler("limited")?);
        definition["limits"] = json!({"fuel":1});
        self.install_handler(&definition).await?;
        let reply = self
            .http
            .request(
                Method::POST,
                &self.mcp_url(),
                Some(&json!({
                    "jsonrpc":"2.0","id":20,"method":"tools/call","params":{
                        "name":"facade","arguments":{}
                    }
                })),
            )
            .await?;
        ensure!(
            reply.body["error"]["data"]["kind"] == "limit",
            "{}",
            reply.body
        );
        Ok(())
    }

    pub async fn verify_handler_after_forward_refresh(&self) -> Result<()> {
        self.register_forward().await?;
        let component = include_str!("../fixtures/handler_dispatch.wat")
            .replace("TARGET_NAMESPACE", "default")
            .replace("TARGET_NAME", "set_state")
            .replace("NAMESPACE_LENGTH", "7")
            .replace("NAME_LENGTH", "9");
        let path = self.write_handler("dispatch", component)?;
        self.install_handler(&handler_definition(&path)).await?;
        self.refresh_handler_fixture().await?;
        self.configure_handler_target_policy().await?;
        self.verify_handler_dispatch().await?;
        self.verify_handler_target_failure().await?;
        self.verify_handler_tool_error().await?;

        self.successful_request(Method::DELETE, "/api/v1/forwards/controlled-fixture", None)
            .await?;
        let tools = self.http.tools(&self.mcp_url()).await?;
        ensure!(tools.contains("facade") && !tools.contains("set_state"));
        Ok(())
    }

    async fn refresh_handler_fixture(&self) -> Result<()> {
        self.configure_handler_fixture(&["set_state"], "none")
            .await?;
        let refresh = self
            .successful_request(
                Method::POST,
                "/api/v1/forwards/controlled-fixture/refreshes",
                None,
            )
            .await?;
        ensure!(refresh["data"]["tools_discovered"] == 1, "{refresh}");
        let tools = self.http.tools(&self.mcp_url()).await?;
        ensure!(tools == ["facade", "set_state"].map(str::to_owned).into());
        Ok(())
    }

    async fn configure_handler_fixture(&self, tools: &[&str], failure_mode: &str) -> Result<()> {
        let endpoint = self.fixture_url("/control/config");
        let reply = self
            .http
            .request(
                Method::POST,
                &endpoint,
                Some(&json!({
                    "enabledTools":tools, "failureMode":failure_mode, "latencyMillis":0
                })),
            )
            .await?;
        ensure!(
            reply.status == 200,
            "fixture configuration failed: {}",
            reply.body
        );
        Ok(())
    }

    pub async fn verify_generated_bindings_after_replacement(&self) -> Result<()> {
        let forward = json!({
            "name":"progressive-fixture","namespaceBase":"fixture","address":self.fixture_url("/mcp")
        });
        let collection = "/api/rhaf/v1/forwards";
        let item = "/api/rhaf/v1/forwards/progressive-fixture";
        let registration = self
            .successful_request(Method::POST, collection, Some(&forward))
            .await?;
        let bindings = self.generate_progressive_bindings()?;
        self.successful_request(Method::PUT, HANDLERS, Some(&bindings))
            .await?;
        self.successful_request(Method::PUT, item, Some(&forward))
            .await?;
        let search = "/api/v1/tool-handlers/fixture-progressive/search";
        let binding = self.successful_request(Method::GET, search, None).await?;
        let tool = &binding["data"]["tool"];
        let owner = registration["data"]["registrationId"]
            .as_str()
            .context("missing registration ID")?;
        ensure!(tool["labels"]["rhaf.lifecycle/generated-binding"] == owner);
        ensure!(tool["forwardId"].is_null());
        self.successful_request(
            Method::POST,
            "/api/v1/namespaces",
            Some(&json!({"name":"integration","members":["fixture-all","fixture-progressive"]})),
        )
        .await?;
        self.verify_generated_search().await
    }

    fn generate_progressive_bindings(&self) -> Result<Value> {
        let component = self.result_handler("generated")?;
        let output = Command::new(CORE)
            .args(["progressive-bindings", "--base", "fixture", "--component"])
            .arg(component)
            .output()?;
        ensure!(
            output.status.success(),
            "cannot generate progressive bindings: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    }

    async fn verify_generated_search(&self) -> Result<()> {
        let url = self.virtual_mcp_url();
        ensure!(
            self.http.tools(&url).await?
                == [
                    "fixture-progressive/describe",
                    "fixture-progressive/invoke",
                    "fixture-progressive/search",
                    "fixture-all/read_state",
                    "fixture-all/set_state",
                ]
                .map(str::to_owned)
                .into()
        );
        let reply = self
            .http
            .rpc(
                &url,
                "tools/call",
                Some(json!({"name":"fixture-progressive/search","arguments":{}})),
                Some(2),
            )
            .await?;
        ensure!(reply.body["structuredContent"] == json!({"version":"generated"}));
        Ok(())
    }

    async fn configure_handler_target_policy(&self) -> Result<()> {
        self.successful_request(Method::PUT, "/api/v1/action-policies", Some(&json!({
            "policy":{"rules":[{
                "id":"nested-target-deny","effect":"deny","selectors":{
                    "operation":"tools/call","target_name":{"matcher":"exact","value":"set_state"}
                }
            }]}
        }))).await?;
        Ok(())
    }

    async fn verify_handler_dispatch(&self) -> Result<()> {
        let arguments = json!({"target":"wasm-handler", "value":17, "enabled":true,
            "metadata":{"samples":[1, false]}});
        let result = self
            .http
            .call(&self.mcp_url(), "facade", arguments.clone())
            .await?;
        ensure!(
            result
                == json!({"target":arguments["target"],"state":{
                    "value":arguments["value"],"enabled":arguments["enabled"],
                    "metadata":arguments["metadata"]
                }}),
            "WASM target changed typed arguments or result: {result}"
        );
        let events = self.audit_events().await?;
        ensure!(events.iter().any(|event| event["operation"] == "tools/call"
            && event["target"] == "set_state"
            && event["filter"] == "wanaku_action_policy"
            && event["attributes"]["deny_rule_ids"] == json!(["nested-target-deny"])));
        Ok(())
    }

    async fn verify_handler_target_failure(&self) -> Result<()> {
        let endpoint = self.fixture_url("/control/state");
        let before = self.http.request(Method::GET, &endpoint, None).await?;
        let failure = self
            .http
            .request(
                Method::POST,
                &self.mcp_url(),
                Some(&json!({
                    "jsonrpc":"2.0","id":21,"method":"tools/call","params":{
                        "name":"facade","arguments":{"target":"wasm-handler","value":"invalid"}
                    }
                })),
            )
            .await?;
        ensure!(
            failure.body["error"]["code"] == -32602,
            "invalid target arguments accepted: {}",
            failure.body
        );
        let after = self.http.request(Method::GET, &endpoint, None).await?;
        ensure!(before.body["callCount"] == after.body["callCount"]);
        Ok(())
    }

    async fn verify_handler_tool_error(&self) -> Result<()> {
        let tools = ["read_state", "set_state"];
        self.configure_handler_fixture(&tools, "before").await?;
        let reply = self
            .http
            .rpc(
                &self.mcp_url(),
                "tools/call",
                Some(json!({"name":"facade","arguments":{
                    "target":"failed-handler","value":17,"enabled":true
                }})),
                Some(22),
            )
            .await?;
        ensure!(reply.body["isError"] == true, "{}", reply.body);
        ensure!(reply.body["content"][0]["text"] == "Controlled failure before effect");
        self.configure_handler_fixture(&tools, "none").await
    }

    async fn install_result_handler(&self, version: &str) -> Result<()> {
        self.install_handler(&handler_definition(&self.result_handler(version)?))
            .await
    }

    fn result_handler(&self, version: &str) -> Result<PathBuf> {
        let result = json!({"content":[], "structuredContent":{"version":version}});
        let result = result.to_string();
        let component = include_str!("../fixtures/handler_result.wat")
            .replace("RESULT_JSON", &result.replace('"', "\\22"))
            .replace("RESULT_LENGTH", &result.len().to_string());
        self.write_handler(version, component)
    }

    fn write_handler(&self, version: &str, content: String) -> Result<PathBuf> {
        let path = self.evidence.join(format!("{version}.wat"));
        std::fs::write(&path, content)?;
        Ok(path)
    }

    async fn install_handler(&self, definition: &Value) -> Result<()> {
        let result = self
            .successful_request(Method::PUT, HANDLERS, Some(&json!([definition])))
            .await?;
        ensure!(result["data"]["activated"] == true, "{result}");
        let binding = self.successful_request(Method::GET, BINDING, None).await?;
        let tool = &binding["data"]["tool"];
        ensure!(
            tool["id"]
                .as_str()
                .context("handler binding ID missing")?
                .starts_with("wasm-")
        );
        ensure!(tool["forwardId"].is_null());
        Ok(())
    }

    async fn verify_handler_result(&self, version: &str) -> Result<()> {
        ensure!(self.http.tools(&self.mcp_url()).await?.contains("facade"));
        let reply = self
            .http
            .rpc(
                &self.mcp_url(),
                "tools/call",
                Some(json!({"name":"facade","arguments":{}})),
                Some(2),
            )
            .await?;
        ensure!(
            reply.body["structuredContent"] == json!({"version":version}),
            "{}",
            reply.body
        );
        Ok(())
    }

    async fn successful_request(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value> {
        let reply = self
            .http
            .request(method, &self.management_url(path), body)
            .await?;
        ensure!(
            (200..300).contains(&reply.status),
            "{path}: {} {}",
            reply.status,
            reply.body
        );
        Ok(reply.body)
    }
}

fn handler_definition(path: &Path) -> Value {
    json!({
        "tool":{
            "name":"facade","type":"wasm","namespace":"default","uri":"wasm:default/facade",
            "inputSchema":{"type":"object"},"description":"Test the attached handler"
        },
        "path":path,"allowed_namespaces":["default"]
    })
}
